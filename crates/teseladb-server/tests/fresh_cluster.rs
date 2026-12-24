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
            (
                "writes_answer_at_once_while_their_ranges_change_cores_on_every_node",
                writes_answer_at_once_while_their_ranges_change_cores_on_every_node,
            ),
            (
                "bulk_writes_keep_their_writes_while_their_ranges_are_cut_merged_and_moved",
                bulk_writes_keep_their_writes_while_their_ranges_are_cut_merged_and_moved,
            ),
            (
                "the_chunks_of_a_file_deleted_right_after_they_were_written_are_gone",
                the_chunks_of_a_file_deleted_right_after_they_were_written_are_gone,
            ),
            (
                "a_collection_made_or_dropped_on_one_node_is_so_for_the_next_command_on_another",
                a_collection_made_or_dropped_on_one_node_is_so_for_the_next_command_on_another,
            ),
            (
                "a_drop_answers_at_once_while_the_ranges_of_its_collection_are_cut_and_moved",
                a_drop_answers_at_once_while_the_ranges_of_its_collection_are_cut_and_moved,
            ),
            (
                "a_dropped_collection_keeps_no_document_once_its_drop_answered",
                a_dropped_collection_keeps_no_document_once_its_drop_answered,
            ),
            (
                "the_first_operations_on_a_new_collection_answer_at_once",
                the_first_operations_on_a_new_collection_answer_at_once,
            ),
            (
                "the_reads_of_a_command_keep_their_fast_paths_on_ranges_other_nodes_lead",
                the_reads_of_a_command_keep_their_fast_paths_on_ranges_other_nodes_lead,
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

/// The ranges of the cluster as `teseladb admin ranges` gives them on `at`: identifier and core.
#[cfg(target_os = "linux")]
fn range_cores(at: &str) -> Vec<(u64, u16)> {
    let argv: Vec<String> =
        ["admin", "--node", at, "--format", "json", "ranges"].map(str::to_owned).to_vec();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    if teseladb_server::run(&argv, &mut out, &mut err, &|| true) != 0 {
        return Vec::new();
    }
    let compact: String =
        String::from_utf8_lossy(&out).chars().filter(|c| !c.is_whitespace()).collect();
    let digits =
        |s: &str| s.split(|c: char| !c.is_ascii_digit()).next().and_then(|d| d.parse().ok());
    compact
        .split("\"_id\":")
        .skip(1)
        .filter_map(|chunk| {
            let id = digits(chunk)?;
            let core =
                chunk.find("\"core\":").and_then(|k| digits(&chunk[k + "\"core\":".len()..]))?;
            Some((id, u16::try_from(core).ok()?))
        })
        .collect()
}

/// Asks the cluster through `at` to move range `g` to `core`; whether it took the move.
#[cfg(target_os = "linux")]
fn relocate(at: &str, g: u64, core: u16) -> bool {
    let (g, core) = (g.to_string(), core.to_string());
    let argv: Vec<String> = ["admin", "--node", at, "range", "relocate", &g, "--core", &core]
        .map(str::to_owned)
        .to_vec();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    teseladb_server::run(&argv, &mut out, &mut err, &|| true) == 0
}

/// How long a write may take while its range changes cores: well under the 10 to 30 s seen.
#[cfg(target_os = "linux")]
const MOVE_WRITE: Duration = Duration::from_secs(3);

/// Writes keep answering at once while their ranges change cores on every node of a cluster (007
/// FR-011): in the drivers' runs a write proposed on a range's leader right after the range
/// arrived on its new core went unanswered for 10 to 30 s (ranges 43 and 268), while the range
/// cut in 50 ms a moment later.
#[cfg(target_os = "linux")]
fn writes_answer_at_once_while_their_ranges_change_cores_on_every_node() {
    let opts = DevOpts { nodes: 3, cores: 2, port: 0, test_commands: false };
    let nodes = teseladb_server::dev::start(
        std::path::Path::new(env!("CARGO_BIN_EXE_teseladb")),
        &opts,
        None,
    )
    .unwrap();
    changes_on_every_node(&nodes);
    // The drivers' runs had the machine busy: the moves then take longer, and writes land in them.
    let _load = Load::start();
    let at = nodes[0].admin_addr().expect("an administration port").to_string();
    let mut c = Client::new(&nodes[0]);
    prompt(&mut c, Document::new().with("insert", "m").with("documents", docs(0..20)));
    // Each write has a document and an index entry, as the drivers' writes of two keys.
    prompt(&mut c, Document::new().with("createIndexes", "m").with("indexes", index("v")));
    let stop = Arc::new(AtomicBool::new(false));
    let writers: Vec<_> = (0..6)
        .map(|k| {
            let stop = stop.clone();
            let mut w = Client::new(&nodes[k % 3]);
            std::thread::spawn(move || {
                let mut slow = Vec::new();
                let mut id = 1_000 + i32::try_from(k).unwrap() * 100_000;
                while !stop.load(Ordering::Acquire) {
                    let one =
                        Document::new().with("insert", "m").with("documents", docs(id..id + 1));
                    let t = Instant::now();
                    let r = w.run("fresh", one);
                    if !ok(&r) || t.elapsed() > MOVE_WRITE {
                        slow.push(format!("{id} after {:?}: {r:?}", t.elapsed()));
                    }
                    id += 1;
                }
                slow
            })
        })
        .collect();
    let mut moved = 0;
    for round in 0..12 {
        // A collection made now is cut at its partitions, its halves born for their cores
        // (FR-040), and moved again below while they are born: the drivers' runs saw halves moved
        // to a core and back within 5 s, and writes and statistics wait on them for minutes.
        let coll = format!("p{round}");
        let rows = docs(0..30);
        prompt(&mut c, Document::new().with("insert", coll.as_str()).with("documents", rows));
        for (g, core) in range_cores(&at) {
            // Group 0's own range and a range busy with a cut or a move are left alone.
            if g > 0 && relocate(&at, g, 1 - core) {
                moved += 1;
            }
        }
        // A unique index over the new collection's documents, as the suites build right after.
        let unique = Value::Array(vec![Value::Document(
            Document::new()
                .with("key", Document::new().with("v", 1))
                .with("name", "v_1")
                .with("unique", true),
        )]);
        prompt(
            &mut c,
            Document::new().with("createIndexes", coll.as_str()).with("indexes", unique),
        );
        let more = docs(30..60);
        prompt(&mut c, Document::new().with("insert", coll.as_str()).with("documents", more));
        // The moves of the round run while the writers write.
        std::thread::sleep(Duration::from_secs(1 + round % 2));
    }
    std::thread::sleep(Duration::from_secs(5));
    stop.store(true, Ordering::Release);
    let slow: Vec<String> = writers.into_iter().flat_map(|w| w.join().unwrap()).collect();
    assert!(moved > 6, "only {moved} moves taken");
    eprintln!("{moved} moves taken");
    assert!(slow.is_empty(), "{} slow or failed writes: {:?}", slow.len(), slow.first());
    assert!(nodes.into_iter().map(NodeProc::stop).all(|s| s.success()));
}

/// Runs `teseladb admin --node at <words>`; whether it answered ok.
#[cfg(target_os = "linux")]
fn admin(at: &str, words: &[&str]) -> bool {
    let argv: Vec<String> =
        ["admin", "--node", at].iter().chain(words).map(|w| (*w).to_owned()).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    teseladb_server::run(&argv, &mut out, &mut err, &|| true) == 0
}

/// The reference server's `InterruptedDueToReplStateChange`: a barrier that left a command's
/// writes in doubt.
#[cfg(target_os = "linux")]
const WRITES_IN_DOUBT: i32 = 11_602;

/// Whether answer `r` of a write command carries code `code`, as the command's error, a write's
/// error or its write concern's.
#[cfg(target_os = "linux")]
fn carries(r: &Document, code: i32) -> bool {
    let is = |d: &Document| d.get("code") == Some(&Value::from(code));
    let in_list = match r.get("writeErrors") {
        Some(Value::Array(errors)) => {
            errors.iter().any(|e| matches!(e, Value::Document(d) if is(d)))
        }
        _ => false,
    };
    let in_concern = matches!(r.get("writeConcernError"), Some(Value::Document(d)) if is(d));
    is(r) || in_list || in_concern
}

/// The lines of each node's global log, each with the node's place in `nodes`.
#[cfg(target_os = "linux")]
fn logged_lines(nodes: &[NodeProc]) -> Vec<String> {
    let mut out = Vec::new();
    for (k, n) in nodes.iter().enumerate() {
        let r = Client::new(n).run("admin", Document::new().with("getLog", "global"));
        if let Some(Value::Array(lines)) = r.get("log") {
            for l in lines {
                if let Value::String(s) = l {
                    out.push(format!("node {k}: {s}"));
                }
            }
        }
    }
    out
}

/// How many of node `n`'s core ticks ran past their time by more than 128 ms, 512 ms, 1 s and 2 s,
/// of all of them, from its `/metrics` (`core_tick_late`, 012 FR-015).
#[cfg(target_os = "linux")]
fn ticks_late(n: &NodeProc) -> String {
    let Some(at) = n.admin_addr() else { return "no administration port".to_owned() };
    let Ok((_, body)) = teseladb_server::admin_http::request(
        &at.to_string(),
        teseladb_server::admin_http::Method::Get,
        "/metrics",
        b"",
    ) else {
        return "no metrics".to_owned();
    };
    let text = String::from_utf8_lossy(&body);
    let bucket = |le: &str| {
        let key = format!("teseladb_stage_seconds_bucket{{stage=\"core_tick_late\",le=\"{le}\"}} ");
        text.lines()
            .find_map(|l| l.strip_prefix(key.as_str()))
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(0)
    };
    let all = bucket("+Inf");
    let over = |le: &str| all - bucket(le);
    format!(
        "core ticks late >128 ms {}, >512 ms {}, >1 s {}, >2 s {} of {all}",
        over("0.131072"),
        over("0.524288"),
        over("1.048576"),
        over("2.097152")
    )
}

/// The moves and cuts the bulk-write test needs the cluster to have taken (more than these), the
/// rounds of range changes it always runs, and the most it runs while they are not taken yet.
#[cfg(target_os = "linux")]
const MIN_MOVES: usize = 6;
#[cfg(target_os = "linux")]
const MIN_CUTS: usize = 3;
#[cfg(target_os = "linux")]
const MIN_ROUNDS: usize = 16;
#[cfg(target_os = "linux")]
const MAX_ROUNDS: usize = 48;

/// One command of several write statements, one of them an `updateMany`, as the drivers' bulk
/// writes that failed with 11602: writer `k`'s document `id` and every document of the writer.
#[cfg(target_os = "linux")]
fn bulk(k: i32, id: i32) -> Document {
    let one = Document::new()
        .with("q", Document::new().with("_id", id))
        .with("u", Document::new().with("$set", Document::new().with("w", k).with("v", id)))
        .with("upsert", true);
    let many = Document::new()
        .with("q", Document::new().with("w", k))
        .with("u", Document::new().with("$inc", Document::new().with("n", 1)))
        .with("multi", true);
    let updates = Value::Array(vec![Value::Document(one), Value::Document(many)]);
    Document::new().with("update", "bulk").with("updates", updates)
}

/// A command of several writes never fails with its writes in doubt (11602) while its ranges are
/// cut, merged and change cores (005 FR-036, 007 FR-011): the drivers' bulk writes with an
/// `updateMany` failed so while the cluster moved their ranges, and a driver retries none of
/// them. Each write a leader took is followed to its range's leader as it is now.
#[cfg(target_os = "linux")]
fn bulk_writes_keep_their_writes_while_their_ranges_are_cut_merged_and_moved() {
    let opts = DevOpts { nodes: 3, cores: 2, port: 0, test_commands: false };
    let nodes = teseladb_server::dev::start(
        std::path::Path::new(env!("CARGO_BIN_EXE_teseladb")),
        &opts,
        None,
    )
    .unwrap();
    changes_on_every_node(&nodes);
    let _load = Load::start();
    let at = nodes[0].admin_addr().expect("an administration port").to_string();
    let mut c = Client::new(&nodes[0]);
    prompt(&mut c, Document::new().with("insert", "bulk").with("documents", docs(0..40)));
    prompt(&mut c, Document::new().with("createIndexes", "bulk").with("indexes", index("w")));
    let stop = Arc::new(AtomicBool::new(false));
    let writers: Vec<_> = (0..6)
        .map(|k| {
            let stop = stop.clone();
            let mut w = Client::new(&nodes[usize::try_from(k).unwrap() % 3]);
            std::thread::spawn(move || {
                let (mut lost, mut failed, mut ran) = (Vec::new(), 0, 0);
                let mut id = 1_000 + k * 100_000;
                while !stop.load(Ordering::Acquire) {
                    let r = w.run("fresh", bulk(k, id));
                    if carries(&r, WRITES_IN_DOUBT) {
                        lost.push(format!("writer {k}, document {id}: {r:?}"));
                    } else if !ok(&r) || r.get("writeErrors").is_some() {
                        failed += 1;
                    }
                    ran += 1;
                    id += 1;
                }
                (lost, failed, ran)
            })
        })
        .collect();
    let (mut moved, mut cut) = (0, 0);
    // At least 16 rounds, and more while the cluster has not yet taken the moves and cuts the test
    // needs: a split asked while the range's previous change still settles is refused, which on a
    // loaded machine left 3 cuts in 16 rounds (7-12-2026).
    let enough = |moved: usize, cut: usize| moved > MIN_MOVES && cut > MIN_CUTS;
    let mut round = 0;
    while round < MIN_ROUNDS || (!enough(moved, cut) && round < MAX_ROUNDS) {
        for (g, core) in range_cores(&at) {
            if g == 0 {
                continue;
            }
            match round % 3 {
                0 => cut += usize::from(admin(&at, &["range", "split", &g.to_string()])),
                1 => moved += usize::from(relocate(&at, g, 1 - core)),
                _ if std::env::var_os("TESELADB_TEST_NO_MERGES").is_some() => {
                    moved += usize::from(relocate(&at, g, 1 - core));
                }
                _ => {
                    admin(&at, &["range", "merge", &g.to_string()]);
                }
            }
        }
        std::thread::sleep(Duration::from_millis(700));
        round += 1;
    }
    std::thread::sleep(Duration::from_secs(3));
    stop.store(true, Ordering::Release);
    let (mut lost, mut failed, mut ran) = (Vec::new(), 0, 0);
    for w in writers {
        let (l, f, r) = w.join().unwrap();
        lost.extend(l);
        failed += f;
        ran += r;
    }
    eprintln!("{ran} bulk writes, {failed} failed otherwise, {moved} moves, {cut} cuts");
    assert!(enough(moved, cut), "only {moved} moves and {cut} cuts taken in {round} rounds");
    // Each link between these live nodes that went down, always (a drop between live nodes is a
    // defect to find); and on failure why each barrier failed and each change of a range's leader,
    // as the nodes logged them.
    // How late each node's core ticks ran: a node whose ticks all ran late was not given the CPU.
    for (k, n) in nodes.iter().enumerate() {
        eprintln!("node {k}: {}", ticks_late(n));
    }
    let logged = logged_lines(&nodes);
    let links = logged.iter().filter(|s| s.contains(teseladb_server::link_log::LINK_DOWN));
    for l in links {
        eprintln!("{l}");
    }
    let why: Vec<&String> = match lost.is_empty() {
        true => Vec::new(),
        false => logged
            .iter()
            .filter(|s| {
                s.contains("barrier")
                    || s.contains(teseladb_server::leader_log::LEADER_CHANGED)
                    || s.contains(teseladb_server::link_log::LINK_DOWN)
            })
            .collect(),
    };
    assert!(lost.is_empty(), "{} bulk writes in doubt: {:?}; {why:#?}", lost.len(), lost.first());
    assert!(nodes.into_iter().map(NodeProc::stop).all(|s| s.success()));
}

/// The chunks of a file as a driver's GridFS stores them: [`CHUNKS`] of [`CHUNK_BYTES`].
#[cfg(target_os = "linux")]
const CHUNKS: i32 = 49;
#[cfg(target_os = "linux")]
const CHUNK_BYTES: usize = 1024;

/// The chunks of a file deleted by its identifier right after they were written are gone at once
/// (007 FR-040, 006): the drivers' GridFS, on an upload given up, deletes its chunks with a
/// `deleteMany` over `files_id`, and in their runs all 49 chunks were still there 25 s later.
#[cfg(target_os = "linux")]
fn the_chunks_of_a_file_deleted_right_after_they_were_written_are_gone() {
    let opts = DevOpts { nodes: 3, cores: 2, port: 0, test_commands: false };
    let nodes = teseladb_server::dev::start(
        std::path::Path::new(env!("CARGO_BIN_EXE_teseladb")),
        &opts,
        None,
    )
    .unwrap();
    changes_on_every_node(&nodes);
    let mut clients: Vec<Client> = nodes.iter().map(Client::new).collect();
    let key = Document::new().with("files_id", 1).with("n", 1);
    let unique = Value::Array(vec![Value::Document(
        Document::new().with("key", key).with("name", "files_id_1_n_1").with("unique", true),
    )]);
    let mut left = Vec::new();
    for file in 0..12u8 {
        let on = usize::from(file) % 3;
        let id = Value::ObjectId([file + 1; 12]);
        // A bucket of its own, its index made right before its chunks on another node, as a
        // driver's first upload makes it through whichever node its pool picks.
        // Odd files reuse the bucket of the file before, dropped first, as the driver's tests
        // drop their bucket before each test.
        let chunks = format!("fs{}.chunks", file / 2);
        if file % 2 == 1 {
            prompt(&mut clients[(on + 2) % 3], Document::new().with("drop", chunks.as_str()));
        }
        let index = Document::new().with("createIndexes", chunks.as_str());
        prompt(&mut clients[(on + 1) % 3], index.with("indexes", unique.clone()));
        for n in 0..CHUNKS {
            let b = u8::try_from(n).expect("49 chunks");
            let chunk = Document::new()
                .with("_id", Value::ObjectId([file + 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, b]))
                .with("files_id", id.clone())
                .with("n", n)
                .with("data", Value::Binary { subtype: 0, bytes: vec![b; CHUNK_BYTES] });
            let documents = Value::Array(vec![Value::Document(chunk)]);
            prompt(
                &mut clients[on],
                Document::new().with("insert", chunks.as_str()).with("documents", documents),
            );
        }
        // An even file's chunks stay: the drop before the next file takes them.
        if file % 2 == 0 {
            continue;
        }
        let q = Document::new().with("files_id", id.clone());
        let delete = Document::new().with("q", q.clone()).with("limit", 0);
        let deletes = Value::Array(vec![Value::Document(delete)]);
        // A driver's pool sends the delete to the node of the inserts or to another one.
        let by = if file % 4 == 1 { on } else { (on + 1) % 3 };
        let r = clients[by]
            .run("fresh", Document::new().with("delete", chunks.as_str()).with("deletes", deletes));
        let count = clients[(on + 2) % 3]
            .run("fresh", Document::new().with("count", chunks.as_str()).with("query", q));
        // The whole collection, as the driver's test counts it (`countDocuments()`): an
        // aggregation that counts every document, and `count` without a filter.
        let pipeline = Value::Array(vec![
            Value::Document(Document::new().with("$match", Document::new())),
            Value::Document(Document::new().with(
                "$group",
                Document::new().with("_id", 1).with("n", Document::new().with("$sum", 1)),
            )),
        ]);
        let all = Document::new()
            .with("aggregate", chunks.as_str())
            .with("pipeline", pipeline)
            .with("cursor", Document::new());
        let all = clients[(on + 2) % 3].run("fresh", all);
        let plain = clients[on].run("fresh", Document::new().with("count", chunks.as_str()));
        let none_left = batch(&all, "firstBatch").is_empty();
        if !ok(&r)
            || r.get("n") != Some(&Value::from(CHUNKS))
            || count.get("n") != Some(&Value::from(0))
            || !none_left
            || plain.get("n") != Some(&Value::from(0))
        {
            left.push(format!("file {file}: delete {r:?}, count {count:?}, {all:?}, {plain:?}"));
        }
    }
    drop(clients);
    assert!(left.is_empty(), "{} files kept chunks: {left:?}", left.len());
    assert!(nodes.into_iter().map(NodeProc::stop).all(|s| s.success()));
}

/// The documents of `coll` as node `c` finds them: their `x`.
#[cfg(target_os = "linux")]
fn xs_of(c: &mut Client, coll: &str) -> Vec<Value> {
    let r = c.run("fresh", Document::new().with("find", coll).with("filter", Document::new()));
    assert!(ok(&r), "find {coll}: {r:?}");
    batch(&r, "firstBatch")
        .into_iter()
        .filter_map(|d| match d {
            Value::Document(d) => d.get("x").cloned(),
            _ => None,
        })
        .collect()
}

/// How many times a collection is dropped, made again and made new on one node and used on another.
#[cfg(target_os = "linux")]
const NAME_ROUNDS: usize = 6;

/// A collection dropped and made again on one node, and one made new there, are so for the next
/// command on any other (007 FR-001): the drivers send the command after a `drop` or a `create` to
/// whichever node their pool picks. A node whose copy of Group 0 was behind still wrote into the
/// dropped collection, so the document went with it (the Swift driver's first `insertOne` after the
/// runner's drop failed with E11000), and listed no collection just made (the Go driver's
/// `listCollections` right after `create` gave none). The node that takes the next command is held
/// stopped while the change is made, so its copy is behind when the command reaches it.
#[cfg(target_os = "linux")]
fn a_collection_made_or_dropped_on_one_node_is_so_for_the_next_command_on_another() {
    let opts = DevOpts { nodes: 3, cores: 2, port: 0, test_commands: false };
    let nodes = teseladb_server::dev::start(
        std::path::Path::new(env!("CARGO_BIN_EXE_teseladb")),
        &opts,
        None,
    )
    .unwrap();
    changes_on_every_node(&nodes);
    let mut clients: Vec<Client> = nodes.iter().map(Client::new).collect();
    let one = |x: &str| {
        let doc = Document::new().with("_id", 1).with("x", x);
        Value::Array(vec![Value::Document(doc)])
    };
    let mut wrong = Vec::new();
    for round in 0..NAME_ROUNDS {
        let (on, then) = (round % 3, (round + 1) % 3);
        prompt(&mut clients[on], Document::new().with("drop", "again"));
        let insert = Document::new().with("insert", "again").with("documents", one("old"));
        prompt(&mut clients[on], insert);
        // The other node knows the collection and its document before the drop.
        until("the document on the other node", || {
            (xs_of(&mut clients[then], "again") == vec![Value::from("old")]).then_some(())
        });
        signal(&nodes[then], "STOP");
        let t = Instant::now();
        let r = clients[on].run("fresh", Document::new().with("drop", "again"));
        assert!(ok(&r), "round {round}: drop: {r:?} after {:?}", t.elapsed());
        let insert = Document::new().with("insert", "again").with("documents", one("new"));
        clients[then].send("fresh", insert);
        signal(&nodes[then], "CONT");
        let r = clients[then].receive();
        if !ok(&r) || r.get("n") != Some(&Value::from(1)) || r.get("writeErrors").is_some() {
            wrong.push(format!("round {round}: insert on node {then} after the drop: {r:?}"));
        }
        let found = xs_of(&mut clients[on], "again");
        if found != vec![Value::from("new")] {
            wrong.push(format!("round {round}: node {on} found {found:?} after the drop"));
        }
        // A collection made new on one node is listed by the next command on another.
        let made = format!("made{round}");
        signal(&nodes[then], "STOP");
        let t = Instant::now();
        let r = clients[on].run("fresh", Document::new().with("create", made.as_str()));
        assert!(ok(&r), "round {round}: create: {r:?} after {:?}", t.elapsed());
        let filter = Document::new().with("name", made.as_str());
        clients[then]
            .send("fresh", Document::new().with("listCollections", 1).with("filter", filter));
        signal(&nodes[then], "CONT");
        let r = clients[then].receive();
        if !ok(&r) || batch(&r, "firstBatch").len() != 1 {
            wrong.push(format!("round {round}: node {then} listed {r:?} right after the create"));
        }
    }
    drop(clients);
    assert!(wrong.is_empty(), "{} wrong answers: {wrong:#?}", wrong.len());
    assert!(nodes.into_iter().map(NodeProc::stop).all(|s| s.success()));
}

/// How many collections the drop test makes and drops while their ranges change.
#[cfg(target_os = "linux")]
const DROP_ROUNDS: usize = 12;

/// A drop answers well inside a command's deadline while the ranges of its collection are cut at its
/// partitions and moved between cores (007 FR-011, FR-040), and the collection made again under the
/// same name holds only its new documents: in the Rust driver's runs a `drop` of a collection made a
/// moment before answered after 189 s, 303 s and 4 058 s, and the C driver's after 306 s.
#[cfg(target_os = "linux")]
fn a_drop_answers_at_once_while_the_ranges_of_its_collection_are_cut_and_moved() {
    let opts = DevOpts { nodes: 3, cores: 2, port: 0, test_commands: false };
    let nodes = teseladb_server::dev::start(
        std::path::Path::new(env!("CARGO_BIN_EXE_teseladb")),
        &opts,
        None,
    )
    .unwrap();
    changes_on_every_node(&nodes);
    let _load = Load::start();
    let at = nodes[0].admin_addr().expect("an administration port").to_string();
    let mut clients: Vec<Client> = nodes.iter().map(Client::new).collect();
    let mut wrong = Vec::new();
    for round in 0..DROP_ROUNDS {
        let coll = format!("d{}", round % 4);
        let coll = coll.as_str();
        let (on, by) = (round % 3, (round + 1) % 3);
        prompt(
            &mut clients[on],
            Document::new().with("insert", coll).with("documents", docs(0..30)),
        );
        prompt(
            &mut clients[on],
            Document::new().with("createIndexes", coll).with("indexes", index("v")),
        );
        // The collection's ranges are cut at its partitions as it is born; they move now as well.
        for (g, core) in range_cores(&at) {
            if g > 0 {
                relocate(&at, g, 1 - core);
            }
        }
        let t = Instant::now();
        let r = clients[by].run("fresh", Document::new().with("drop", coll));
        if !ok(&r) || t.elapsed() > PROMPT {
            wrong.push(format!("round {round}: drop on node {by}: {r:?} after {:?}", t.elapsed()));
        }
        prompt(
            &mut clients[on],
            Document::new().with("insert", coll).with("documents", docs(100..103)),
        );
        let r = clients[by].run("fresh", Document::new().with("count", coll));
        if r.get("n") != Some(&Value::from(3)) {
            wrong.push(format!("round {round}: node {by} counted {r:?} after the drop"));
        }
        prompt(&mut clients[by], Document::new().with("drop", coll));
    }
    drop(clients);
    assert!(wrong.is_empty(), "{} wrong answers: {wrong:#?}", wrong.len());
    assert!(nodes.into_iter().map(NodeProc::stop).all(|s| s.success()));
}

/// How many times the purge test makes, fills, reads and drops its collection.
#[cfg(target_os = "linux")]
const PURGE_ROUNDS: usize = 96;

/// The step of the pause between a collection's documents and its drop.
#[cfg(target_os = "linux")]
const PURGE_STEP: Duration = Duration::from_millis(300);

/// The node log line of a purge that found documents of its dropped collection after its pass.
#[cfg(target_os = "linux")]
const KEPT: &str = "a dropped collection kept documents after its purge";

/// The purge of a dropped collection leaves none of its documents (007 FR-042): the Rust driver's
/// retryable-reads tests drop their collection, make it again, insert three documents with a
/// retryable write, read them and drop it, each command on whichever node the pool picks; in one
/// run the purge found the same three documents of a dropped collection again and again for 189 s
/// (range just cut at the collection's second partition), its deletes answered and removing none.
#[cfg(target_os = "linux")]
fn a_dropped_collection_keeps_no_document_once_its_drop_answered() {
    let opts = DevOpts { nodes: 3, cores: 2, port: 0, test_commands: false };
    let nodes = teseladb_server::dev::start(
        std::path::Path::new(env!("CARGO_BIN_EXE_teseladb")),
        &opts,
        None,
    )
    .unwrap();
    changes_on_every_node(&nodes);
    let _load = Load::start();
    let admin_at = nodes[0].admin_addr().expect("an administration port").to_string();
    let mut clients: Vec<Client> = nodes.iter().map(Client::new).collect();
    let three = || {
        let doc = |id: i32| Value::Document(Document::new().with("_id", id).with("x", id * 11));
        Value::Array(vec![doc(1), doc(2), doc(3)])
    };
    let (mut wrong, mut kept) = (Vec::new(), Vec::new());
    for round in 0..PURGE_ROUNDS {
        let at = |k: usize| (round + k) % 3;
        let lsid = Document::new().with(
            "id",
            Value::Binary { subtype: 4, bytes: vec![u8::try_from(round % 251).unwrap(); 16] },
        );
        prompt(&mut clients[at(0)], Document::new().with("drop", "rr"));
        prompt(&mut clients[at(1)], Document::new().with("create", "rr"));
        let insert = Document::new()
            .with("insert", "rr")
            .with("documents", three())
            .with("lsid", lsid)
            .with("txnNumber", 1i64)
            .with("writeConcern", Document::new().with("w", "majority"));
        prompt(&mut clients[at(2)], insert);
        let distinct = Document::new().with("distinct", "rr").with("key", "x");
        prompt(&mut clients[at(0)], distinct);
        // The range of the collection's keys is cut at its second partition a moment after it is
        // made (9 s in the driver's run on a loaded machine): the drop lands before, during and
        // after that cut.
        std::thread::sleep(PURGE_STEP * u32::try_from(round % 8).unwrap());
        // In the driver's run ranges changed cores around it all the time.
        if round % 2 == 0 {
            for (g, core) in range_cores(&admin_at) {
                if g > 0 {
                    relocate(&admin_at, g, 1 - core);
                }
            }
        }
        let t = Instant::now();
        let r = clients[at(1)].run("fresh", Document::new().with("drop", "rr"));
        if !ok(&r) || t.elapsed() > PROMPT {
            wrong.push(format!("round {round}: drop: {r:?} after {:?}", t.elapsed()));
        }
        // The log keeps its last lines only: each round looks at it.
        for l in logged_lines(&nodes).into_iter().filter(|l| l.contains(KEPT)) {
            if !kept.contains(&l) {
                kept.push(l);
            }
        }
    }
    drop(clients);
    assert!(wrong.is_empty() && kept.is_empty(), "{wrong:#?} {kept:#?}");
    assert!(nodes.into_iter().map(NodeProc::stop).all(|s| s.success()));
}

/// How many collections the first-operations test makes, and for how long it times the
/// operations on each after its first write.
#[cfg(target_os = "linux")]
const FIRST_ROUNDS: usize = 12;
#[cfg(target_os = "linux")]
const FIRST_WINDOW: Duration = Duration::from_millis(1_500);

/// The p99 the first operations on a new collection must keep (007 SC-002: a cut stops no
/// write for more than 50 ms p99), and the slowest any of them may take: the Python driver's
/// tests give a command 100 ms of socket time.
#[cfg(target_os = "linux")]
const FIRST_P99: Duration = Duration::from_millis(50);
#[cfg(target_os = "linux")]
const FIRST_MOST: Duration = Duration::from_millis(100);

/// The operations a driver's test sends right after it made its collection, on any node: a
/// count, a distinct, a find, a delete that matches nothing, a one-document insert and
/// `listDatabases` with sizes.
#[cfg(target_os = "linux")]
fn first_operations(coll: &str, id: i32) -> Vec<(&'static str, &'static str, Document)> {
    let none = Document::new().with("q", Document::new().with("_id", -1)).with("limit", 0);
    vec![
        ("count", "fresh", Document::new().with("count", coll)),
        ("distinct", "fresh", Document::new().with("distinct", coll).with("key", "v")),
        ("find", "fresh", Document::new().with("find", coll).with("filter", Document::new())),
        (
            "deleteMany",
            "fresh",
            Document::new()
                .with("delete", coll)
                .with("deletes", Value::Array(vec![Value::Document(none)])),
        ),
        (
            "insert",
            "fresh",
            Document::new().with("insert", coll).with("documents", docs(id..id + 1)),
        ),
        (
            "listDatabases",
            "admin",
            Document::new().with("listDatabases", 1).with("nameOnly", false),
        ),
    ]
}

/// The first operations on a small collection just made answer within the budgets of a write
/// and a read while its ranges are cut at its partitions and moved between cores (007 FR-040,
/// FR-011, SC-002): in the drivers' runs of 7-12-2026 they took 130 to 1 800 ms on the server
/// (the Go driver's `listDatabases` 955 ms and `deleteMany` 1 008 ms against their `maxTimeMS`,
/// the Python driver's retries against a socket time of 100 ms).
#[cfg(target_os = "linux")]
fn the_first_operations_on_a_new_collection_answer_at_once() {
    let opts = DevOpts { nodes: 3, cores: 2, port: 0, test_commands: false };
    let nodes = teseladb_server::dev::start(
        std::path::Path::new(env!("CARGO_BIN_EXE_teseladb")),
        &opts,
        None,
    )
    .unwrap();
    changes_on_every_node(&nodes);
    // Each test of a driver drops its collection and makes it again under the same name: the
    // dropped one's ranges merge and move while the new one's are cut and moved. No threads keep
    // the processors busy here: a node whose process the host held up for a third of a second
    // re-elected all its ranges (diag10 of lane e026-jz), which says nothing of the cuts.
    let mut clients: Vec<Client> = nodes.iter().map(Client::new).collect();
    let (mut took, mut slow) = (Vec::new(), Vec::new());
    for round in 0..FIRST_ROUNDS {
        let coll = format!("first{}", round % 2);
        let coll = coll.as_str();
        let on = round % 3;
        prompt(&mut clients[on], Document::new().with("drop", coll));
        // Made with `create` and then filled, as the unified runners make theirs: a collection
        // a write makes has one partition, and nothing of it is cut.
        prompt(&mut clients[on], Document::new().with("create", coll));
        prompt(
            &mut clients[on],
            Document::new().with("insert", coll).with("documents", docs(0..5)),
        );
        let made = Instant::now();
        let mut id = 1_000;
        while made.elapsed() < FIRST_WINDOW {
            for (k, (name, db, cmd)) in first_operations(coll, id).into_iter().enumerate() {
                let by = (on + k) % 3;
                let t = Instant::now();
                let r = clients[by].run(db, cmd);
                let d = t.elapsed();
                assert!(ok(&r), "round {round}: {name} on node {by}: {r:?} after {d:?}");
                took.push(d);
                if d > FIRST_MOST {
                    let at = made.elapsed();
                    slow.push(format!("round {round}: {name} on node {by} {d:?}, {at:?} in"));
                }
                id += 1;
            }
        }
    }
    took.sort();
    let p99 = took[took.len() * 99 / 100];
    let (p50, most) = (took[took.len() / 2], took[took.len() - 1]);
    drop(clients);
    assert!(
        p99 <= FIRST_P99 && slow.is_empty(),
        "{} operations, p50 {p50:?}, p99 {p99:?}, most {most:?}; {} slow: {slow:#?}",
        took.len(),
        slow.len()
    );
    assert!(nodes.into_iter().map(NodeProc::stop).all(|s| s.success()));
}

/// The tests run on Linux only (D-177): elsewhere the program does nothing.
/// The documents of the collection whose reads are counted: `c` is one of [`COST_OWNERS`] values
/// and `n` counts within it.
#[cfg(target_os = "linux")]
const COST_DOCUMENTS: i32 = 1_200;
#[cfg(target_os = "linux")]
const COST_OWNERS: i32 = 6;
/// The documents a find by the index returns.
#[cfg(target_os = "linux")]
const COST_FOUND: i32 = 30;
/// The rounds each node's client reads: a find by the index, an aggregation by it and one that
/// scans.
#[cfg(target_os = "linux")]
const COST_ROUNDS: i32 = 20;

/// The reads this node's cores served at a mark as a transaction's, one request for each key or
/// part.
#[cfg(target_os = "linux")]
const READS_AS_A_TRANSACTION: &str = "teseladb_core_reads_total{kind=\"txn\"}";
/// Those reads a command makes at most, on average: the spans of an index in the ranges of other
/// nodes, six a command. With a read for each document of those ranges there were 33.
#[cfg(target_os = "linux")]
const READS_AS_A_TRANSACTION_A_COMMAND: f64 = 10.0;
#[cfg(target_os = "linux")]
const LEFT_FOLDS: &str = "teseladb_pushed_fallbacks_total{work=\"fold\"}";
#[cfg(target_os = "linux")]
const RAN_FOR_OTHERS: &str = "teseladb_pushed_ran_for_other_nodes_total";

/// The value of the sample `name`, with its labels, in the `/metrics` of every node, added up; a
/// sample a node has not given yet counts nothing.
#[cfg(target_os = "linux")]
fn counted(nodes: &[NodeProc], name: &str) -> f64 {
    nodes
        .iter()
        .map(|n| {
            let at = n.admin_addr().expect("an administration port").to_string();
            let method = teseladb_server::admin_http::Method::Get;
            let (_, body) = teseladb_server::admin_http::request(&at, method, "/metrics", b"")
                .expect("the node's metrics");
            String::from_utf8_lossy(&body)
                .lines()
                .find_map(|l| l.strip_prefix(name)?.strip_prefix(' ')?.trim().parse::<f64>().ok())
                .unwrap_or(0.0)
        })
        .sum()
}

/// 005 FR-044 on several nodes: the reads of a command at its one mark keep their fast paths on
/// the ranges another node leads. The node that runs the command sends each leader the keys of
/// an index scan's documents in batches and the parts of a fold as work, with the command's
/// mark; it did so only without a mark. With one, each document was a read of its own on the
/// other node's core, as a transaction's, and an aggregation left its fold: on three nodes
/// `control_agg` took 620 ms of median where the reference with three members took 6.55 (002,
/// pass `k2`: 14 million of those reads in 300 s, 6,900 folds left).
#[cfg(target_os = "linux")]
fn the_reads_of_a_command_keep_their_fast_paths_on_ranges_other_nodes_lead() {
    let opts = DevOpts { nodes: 3, cores: 2, port: 0, test_commands: false };
    let nodes = teseladb_server::dev::start(
        std::path::Path::new(env!("CARGO_BIN_EXE_teseladb")),
        &opts,
        None,
    )
    .unwrap();
    changes_on_every_node(&nodes);
    let mut clients: Vec<Client> = nodes.iter().map(Client::new).collect();
    // Created before its first insert: its documents are spread over partitions (D-186).
    prompt(&mut clients[0], Document::new().with("create", "cost"));
    let document = |i: i32| {
        let (c, n) = (i % COST_OWNERS, i / COST_OWNERS);
        Value::Document(Document::new().with("_id", i).with("c", c).with("n", n).with("v", 1))
    };
    for from in (0..COST_DOCUMENTS).step_by(200) {
        let batch: Vec<Value> = (from..from + 200).map(document).collect();
        let insert = Document::new().with("insert", "cost").with("documents", Value::Array(batch));
        prompt(&mut clients[0], insert);
    }
    let key = Document::new().with("c", 1).with("n", 1);
    let by_owner =
        Value::Array(vec![Value::Document(Document::new().with("key", key).with("name", "c_n"))]);
    prompt(
        &mut clients[0],
        Document::new().with("createIndexes", "cost").with("indexes", by_owner),
    );

    let of_owner = |c: i32, from: i32| {
        let n = Document::new().with("$gte", from).with("$lt", from + COST_FOUND);
        Document::new().with("c", c).with("n", n)
    };
    let aggregate = |pipeline: Vec<Document>| {
        let pipeline = Value::Array(pipeline.into_iter().map(Value::Document).collect());
        Document::new()
            .with("aggregate", "cost")
            .with("pipeline", pipeline)
            .with("cursor", Document::new())
    };
    let txn = counted(&nodes, READS_AS_A_TRANSACTION);
    let left = counted(&nodes, LEFT_FOLDS);
    let for_others = counted(&nodes, RAN_FOR_OTHERS);
    // A range is led by one node: from each of the three, two read it on another node.
    for (on, c) in clients.iter_mut().enumerate() {
        for round in 0..COST_ROUNDS {
            let (owner, from) =
                (round % COST_OWNERS, (round * 7) % (COST_DOCUMENTS / COST_OWNERS - COST_FOUND));
            let find = Document::new().with("find", "cost").with("filter", of_owner(owner, from));
            let found = prompt_on(c, "fresh", find);
            assert_eq!(
                batch(&found, "firstBatch").len(),
                COST_FOUND as usize,
                "node {on}, round {round}"
            );
            let sum =
                Document::new().with("_id", "$c").with("v", Document::new().with("$sum", "$v"));
            let by_index = aggregate(vec![
                Document::new().with("$match", of_owner(owner, from)),
                Document::new().with("$group", sum),
            ]);
            let summed = batch(&prompt_on(c, "fresh", by_index), "firstBatch");
            let expected = Document::new().with("_id", owner).with("v", COST_FOUND);
            assert_eq!(summed, vec![Value::Document(expected)], "node {on}, round {round}");
            // And one that reads every document of the collection: `v` has no index.
            let count =
                Document::new().with("_id", Value::Null).with("n", Document::new().with("$sum", 1));
            let by_scan = aggregate(vec![
                Document::new().with("$match", Document::new().with("v", 1)),
                Document::new().with("$group", count),
            ]);
            let all = batch(&prompt_on(c, "fresh", by_scan), "firstBatch");
            let expected = Document::new().with("_id", Value::Null).with("n", COST_DOCUMENTS);
            assert_eq!(all, vec![Value::Document(expected)], "node {on}, round {round}");
        }
    }
    drop(clients);
    let commands = f64::from(3 * 3 * COST_ROUNDS);
    let for_others = counted(&nodes, RAN_FOR_OTHERS) - for_others;
    let left = counted(&nodes, LEFT_FOLDS) - left;
    let txn = counted(&nodes, READS_AS_A_TRANSACTION) - txn;
    let paths = format!(
        "{commands} commands: {for_others} parts and batches run for other nodes, {left} folds \
         left, {txn} reads through the cores as a transaction's"
    );
    assert!(for_others > 0.0, "no node ran a part or a batch for another: {paths}");
    assert!(left.abs() < f64::EPSILON, "aggregations left their fold: {paths}");
    // A document of a range another node leads comes in a batch of its leader's, and a fold's
    // part as work for it: a command reads as a transaction does only the spans of an index in
    // the ranges of other nodes, a few to a command.
    assert!(
        txn <= READS_AS_A_TRANSACTION_A_COMMAND * commands,
        "a read for each document: {paths}"
    );
    assert!(nodes.into_iter().map(NodeProc::stop).all(|s| s.success()));
}

#[cfg(not(target_os = "linux"))]
fn main() {}
