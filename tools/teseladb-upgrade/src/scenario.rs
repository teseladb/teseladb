//! The upgrade, step by step (025 FR-056, SC-017, and the defect of version coexistence the
//! rollout of 0.2.0 hit): three nodes of the published 0.2.2 under an MQL load are replaced one by
//! one by this checkout's binary; midway a node of 0.2.2 that was down catches up by a snapshot
//! of a range whose leader runs the new binary, and a node already upgraded goes back to 0.2.2
//! while another still runs it. After every step the cluster is held still and each node's MQL
//! indicators are measured; no node may log that a range or Group 0 stopped. The SQL answers
//! `CommandNotSupported` until every node runs the new binary, and then answers. Last, with
//! column pieces pinned on every node, lowering the feature compatibility version waits until
//! the nodes, restarted without them, compacted every file that holds one.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use teseladb_bson::Document;

use crate::client::{Client, Reply, number};
use crate::docker::{self, Node};
use crate::load::{self, DB, Indicators, Writer};

/// What the run takes.
#[derive(Clone, Debug)]
pub struct Config {
    /// The published 0.2.2, by digest.
    pub old: String,
    /// This checkout's image (`scripts/release/local-image.sh`).
    pub new: String,
    /// The share of the baseline's rounds per second a node keeps at every step.
    pub min_ratio: f64,
    /// How long each node runs the closed loop at every step.
    pub window: Duration,
}

/// `CommandNotSupported`: the `sql` command while a node of 0.2.2 runs.
const COMMAND_NOT_SUPPORTED: i32 = 115;
/// `CommandNotFound`: the `sql` command on a node of 0.2.2, which has no such command.
const COMMAND_NOT_FOUND: i32 = 59;
/// The label of a node that runs the published 0.2.2.
const OLD_LABEL: &str = "0.2.2";
/// `ConflictingOperationInProgress`: the way down while some node holds column pieces.
const CONFLICTING: i32 = 117;
/// A node's start, a join or an election.
const READY: Duration = Duration::from_secs(120);
/// The documents of the collection the SQL counts, written before the upgrade.
const FIXED: i64 = 1000;
/// Inserts while a node is down: past several snapshots of each range (4,096 entries each), so
/// that its leader no longer holds the entries the node lacks and sends a snapshot.
const WHILE_DOWN: i64 = 5 * 4096;
/// The pieces pinned at the end, as a measurement run pins them.
const PIECES: &str = "TESELADB_COLUMN_PIECES=nested,dictionary,wide,bounds";
/// The longest wait of the way down for the compactions of the nodes.
const WAY_DOWN: Duration = Duration::from_secs(600);

/// The measures of a step before it fails: a node that just restarted may still be catching up.
const MEASURES: u32 = 3;
/// The pause between two measures of a step.
const SETTLE: Duration = Duration::from_secs(15);

/// The image each node runs now, for the report.
type Images = BTreeMap<u8, &'static str>;

/// The run: its steps' indicators by node, or the first failure with its step.
pub struct Run {
    cfg: Config,
    images: Images,
    /// The nodes' indicators of the first step, of nodes 1 to 3.
    baseline: Vec<Indicators>,
    writer: Option<Writer>,
    step: usize,
}

/// The host's address of `node`'s clients' port.
pub(crate) fn addr(node: Node) -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], node.host_port()))
}

pub(crate) fn nodes() -> [Node; 3] {
    [Node(1), Node(2), Node(3)]
}

impl Run {
    /// A run of `cfg`, nothing started yet.
    pub fn new(cfg: Config) -> Run {
        Run { cfg, images: Images::new(), baseline: Vec::new(), writer: None, step: 0 }
    }

    /// Every step, in order.
    pub fn all(&mut self) -> Result<(), String> {
        docker::create()?;
        let old = self.cfg.old.clone();
        let new = self.cfg.new.clone();
        // 1. Three nodes of 0.2.2, the data and the load.
        self.start(Node(1), &old, "0.2.2", false, &[])?;
        self.start(Node(2), &old, "0.2.2", true, &[])?;
        self.start(Node(3), &old, "0.2.2", true, &[])?;
        self.seed()?;
        let all: BTreeMap<u8, SocketAddr> = nodes().iter().map(|n| (n.0, addr(*n))).collect();
        self.writer = Some(Writer::start(all, 1_000_000));
        self.check("three nodes of 0.2.2 (baseline)", Expect::NoSql)?;
        // 2. Node 1, then node 2, on the new binary.
        self.replace(Node(1), &new, "0.3.0", &[])?;
        self.check("node 1 on 0.3.0", Expect::NoSql)?;
        self.replace(Node(2), &new, "0.3.0", &[])?;
        self.check("nodes 1 and 2 on 0.3.0", Expect::NoSql)?;
        // 3. Node 3, of 0.2.2, down while the ranges, all led by new nodes, write past their
        // snapshots: it catches up by a snapshot a new binary wrote.
        self.down(Node(3))?;
        self.write_many(Node(1), "while_down", WHILE_DOWN)?;
        self.start(Node(3), &old, "0.2.2", false, &[])?;
        self.up(Node(3));
        self.check("node 3 of 0.2.2 caught up from new leaders", Expect::NoSql)?;
        // 4. Node 2 back to 0.2.2 while node 3 still runs it.
        self.replace(Node(2), &old, "0.2.2", &[])?;
        self.check("node 2 rolled back to 0.2.2", Expect::NoSql)?;
        // 5. Every node on the new binary: the SQL answers.
        self.replace(Node(2), &new, "0.3.0", &[])?;
        self.check("nodes 1 and 2 on 0.3.0 again", Expect::NoSql)?;
        self.replace(Node(3), &new, "0.3.0", &[])?;
        self.check("every node on 0.3.0", Expect::Sql)?;
        // 6. The way down with column pieces.
        self.way_down(&new)?;
        if let Some(w) = self.writer.take() {
            w.stop();
        }
        Ok(())
    }

    fn say(&self, what: &str) {
        let images: Vec<String> = self.images.iter().map(|(k, v)| format!("{k}={v}")).collect();
        println!("== upgrade [{}] {what}", images.join(" "));
    }

    fn start(
        &mut self,
        node: Node,
        image: &str,
        label: &'static str,
        join: bool,
        env: &[String],
    ) -> Result<(), String> {
        docker::start(node, image, join, env, &[])?;
        self.images.insert(node.0, label);
        self.say(&format!("node {} started", node.0));
        ready(node)
    }

    /// Takes `node` out of the load and stops it.
    fn down(&mut self, node: Node) -> Result<(), String> {
        if let Some(w) = &self.writer {
            w.set(node.0, None);
        }
        self.no_stops(node)?;
        docker::stop(node)?;
        self.images.remove(&node.0);
        self.say(&format!("node {} stopped", node.0));
        Ok(())
    }

    fn up(&self, node: Node) {
        if let Some(w) = &self.writer {
            w.set(node.0, Some(addr(node)));
        }
    }

    /// `node` stopped and started again on `image`, on its own data.
    fn replace(
        &mut self,
        node: Node,
        image: &str,
        label: &'static str,
        env: &[String],
    ) -> Result<(), String> {
        self.down(node)?;
        self.start(node, image, label, false, env)?;
        self.up(node);
        Ok(())
    }

    /// The collection the SQL counts and an index, written by 0.2.2.
    fn seed(&mut self) -> Result<(), String> {
        let mut c = Client::connect(addr(Node(1)), READY)?;
        for id in 0..FIXED {
            c.ok(DB, load::insert("fixed", id))?;
        }
        let index = Document::new().with("key", Document::new().with("k", 1)).with("name", "k_1");
        c.ok(
            DB,
            Document::new()
                .with("createIndexes", "fixed")
                .with("indexes", vec![teseladb_bson::Value::from(index)]),
        )?;
        Ok(())
    }

    /// `n` single inserts through `node` into `coll`, each its own entry of its range's log.
    fn write_many(&mut self, node: Node, coll: &str, n: i64) -> Result<(), String> {
        self.say(&format!("{n} inserts into {coll} through node {}", node.0));
        let mut c = Client::connect(addr(node), READY)?;
        for id in 0..n {
            c.ok(DB, load::insert(coll, id)).map_err(|e| format!("insert {id}: {e}"))?;
        }
        Ok(())
    }

    /// The cluster held still for a step: no node logged a stop, the background writer did not
    /// fail meanwhile, every node runs its closed loop without a failure and keeps up with its
    /// baseline, and the SQL answers as `sql` says.
    fn check(&mut self, what: &str, sql: Expect) -> Result<(), String> {
        self.step += 1;
        let step = self.step;
        self.say(&format!("step {step}: {what}"));
        let before = self.writer.as_ref().map_or(0, Writer::failures);
        for node in nodes() {
            self.no_stops(node)?;
            self.sql(node, sql).map_err(|e| format!("step {step} ({what}): {e}"))?;
        }
        let mut attempt = 0;
        loop {
            attempt += 1;
            let got =
                self.measure(step, attempt).map_err(|e| format!("step {step} ({what}): {e}"))?;
            if self.baseline.is_empty() {
                self.baseline = got;
                break;
            }
            let slower = load::slower_ranks(&got, &self.baseline, self.cfg.min_ratio);
            if slower.is_empty() {
                break;
            }
            if attempt >= MEASURES {
                return Err(format!(
                    "step {step} ({what}): ranks {slower:?} (0 the fastest) below {} of the \
                     baseline's {:?} rounds/s after {MEASURES} measures",
                    self.cfg.min_ratio,
                    self.baseline.iter().map(|b| b.rounds_per_sec).collect::<Vec<_>>()
                ));
            }
            // A node that just started may still be catching up: the cluster is not at rest.
            println!("   ranks {slower:?} below the baseline: measuring again after a pause");
            std::thread::sleep(SETTLE);
        }
        for node in nodes() {
            self.no_stops(node)?;
        }
        if let Some(w) = &self.writer {
            let after = w.failures();
            if after > before {
                let f = w.tally.failures.lock().map(|f| f[before..].to_vec()).unwrap_or_default();
                return Err(format!("step {step} ({what}): the background load failed: {f:?}"));
            }
            let acked = w.tally.acked.load(std::sync::atomic::Ordering::Relaxed);
            println!(
                "   background load: {acked} inserts acknowledged, {after} failures in restarts"
            );
        }
        Ok(())
    }

    /// Each node's closed loop for the window, into a collection of its own for this attempt.
    fn measure(&self, step: usize, attempt: u32) -> Result<Vec<Indicators>, String> {
        let mut got = Vec::with_capacity(3);
        for node in nodes() {
            let coll = format!("ind_{step}_{attempt}_{}", node.0);
            let i = load::indicators(addr(node), &coll, 0, self.cfg.window)
                .map_err(|e| format!("node {}: {e}", node.0))?;
            println!(
                "   node {}: {:.1} rounds/s, slowest {:.1} ms",
                node.0, i.rounds_per_sec, i.worst_ms
            );
            got.push(i);
        }
        Ok(got)
    }

    fn no_stops(&self, node: Node) -> Result<(), String> {
        let log = docker::logs(node)?;
        let stops = docker::stops(&log);
        if stops.is_empty() {
            return Ok(());
        }
        Err(format!("node {} logged that it stopped applying: {stops:?}", node.0))
    }

    /// The `sql` command on `node`: refused while a node of 0.2.2 runs, and once every node runs
    /// the new binary the count of the collection written by 0.2.2, as MQL counts it.
    fn sql(&self, node: Node, sql: Expect) -> Result<(), String> {
        let statement = || Document::new().with("sql", "SELECT count(*) AS n FROM fixed");
        let mut c = Client::connect(addr(node), READY)?;
        match sql {
            Expect::NoSql => {
                let label = self.images.get(&node.0).copied().unwrap_or(OLD_LABEL);
                let want = refusal_of(label);
                match c.run(DB, statement())? {
                    Reply::Failed(code, _) if code == want => Ok(()),
                    other => Err(format!(
                        "node {} ({label}): sql answered {other:?} before 0.3.0 everywhere, not {want}",
                        node.0
                    )),
                }
            }
            Expect::Sql => {
                // The nodes' records of their versions reach Group 0 a moment after they start.
                let until = Instant::now() + READY;
                loop {
                    match c.run(DB, statement())? {
                        Reply::Ok(d) => return count_is(&d, FIXED, node),
                        Reply::Failed(COMMAND_NOT_SUPPORTED, _) if Instant::now() < until => {
                            std::thread::sleep(Duration::from_millis(500));
                        }
                        other => return Err(format!("node {}: sql answered {other:?}", node.0)),
                    }
                }
            }
        }
    }

    /// Lowering the feature compatibility version with column pieces in the files: refused while
    /// the pieces are pinned, and once the nodes run without them it waits for the compactions.
    fn way_down(&mut self, new: &str) -> Result<(), String> {
        let pinned = vec![PIECES.to_owned()];
        for node in nodes() {
            self.replace(node, new, "0.3.0+pieces", &pinned)?;
        }
        self.check("every node writes column pieces (pinned)", Expect::Sql)?;
        self.write_many(Node(1), "cols", 3 * 4096)?;
        for node in nodes() {
            Client::connect(addr(node), READY)?.ok(DB, compact("cols"))?;
        }
        let down = way_down_command;
        let mut admin = Client::connect(addr(Node(1)), READY)?;
        match admin.run("admin", down())? {
            Reply::Failed(CONFLICTING, _) => {}
            other => return Err(format!("the way down with pinned pieces answered {other:?}")),
        }
        self.say("the way down waits while the pieces are pinned");
        for node in nodes() {
            self.replace(node, new, "0.3.0", &[])?;
        }
        let until = Instant::now() + WAY_DOWN;
        loop {
            let mut admin = Client::connect(addr(Node(1)), READY)?;
            match admin.run("admin", down())? {
                Reply::Ok(_) => break,
                Reply::Failed(CONFLICTING, _) if Instant::now() < until => {}
                other => return Err(format!("the way down answered {other:?}")),
            }
        }
        self.say("feature compatibility version 8.3: no node holds a column piece");
        self.check("feature compatibility version 8.3", Expect::Sql)?;
        let up =
            Document::new().with("setFeatureCompatibilityVersion", "9.0").with("confirm", true);
        Client::connect(addr(Node(1)), READY)?.ok("admin", up)?;
        self.check("feature compatibility version 9.0 again", Expect::Sql)
    }
}

/// What the `sql` command answers at a step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Expect {
    /// `CommandNotSupported`: some node runs 0.2.2.
    NoSql,
    /// The statement's rows.
    Sql,
}

/// The way down to 8.3. Without a `maxTimeMS`: the command waits until the node's own deadline
/// and answers `ConflictingOperationInProgress` while pieces are left, whereas a wait cut by the
/// client's `maxTimeMS` answers `MaxTimeMSExpired` (50), as every command does.
fn way_down_command() -> Document {
    Document::new().with("setFeatureCompatibilityVersion", "8.3").with("confirm", true)
}

/// `compact` of `coll` on a node, forced: a node that leads ranges refuses it otherwise (code 20),
/// and here every node has to rewrite its files.
fn compact(coll: &str) -> Document {
    Document::new().with("compact", coll).with("force", true)
}

/// The code the `sql` command is refused with, while some node runs 0.2.2, by a node that runs
/// the image of `label`: 0.2.2 does not know the command; the new binary refuses it.
fn refusal_of(label: &str) -> i32 {
    if label == OLD_LABEL { COMMAND_NOT_FOUND } else { COMMAND_NOT_SUPPORTED }
}

/// Whether the reply `d` of the count holds `want` rows counted.
fn count_is(d: &Document, want: i64, node: Node) -> Result<(), String> {
    let rows = match d.get("cursor") {
        Some(teseladb_bson::Value::Document(c)) => match c.get("firstBatch") {
            Some(teseladb_bson::Value::Array(b)) => b.clone(),
            _ => Vec::new(),
        },
        _ => Vec::new(),
    };
    let n = match rows.first() {
        Some(teseladb_bson::Value::Document(row)) => number(row, "n"),
        _ => None,
    };
    if n == Some(want) {
        return Ok(());
    }
    Err(format!("node {}: the SQL counted {n:?} rows of the {want} MQL wrote", node.0))
}

/// Waits until `node` answers `ping` and takes a write.
pub(crate) fn ready(node: Node) -> Result<(), String> {
    let until = Instant::now() + READY;
    let mut last = String::new();
    while Instant::now() < until {
        let attempt = Client::connect(addr(node), Duration::from_secs(2)).and_then(|mut c| {
            c.ok("admin", Document::new().with("ping", 1))?;
            c.ok(DB, load::insert("ready", 0).with("ordered", false)).or_else(|e| {
                // A document written at an earlier start is there already.
                if e.starts_with("error 11000") { Ok(Document::new()) } else { Err(e) }
            })
        });
        match attempt {
            Ok(_) => return Ok(()),
            Err(e) => last = e,
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    Err(format!("node {} did not get ready: {last}", node.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use teseladb_bson::Value;

    #[test]
    fn the_count_of_the_sql_is_read_from_its_first_row() {
        let row = Document::new().with("n", 1000_i64);
        let batch = Document::new().with("firstBatch", vec![Value::from(row)]);
        let reply = Document::new().with("cursor", batch).with("ok", 1.0);
        assert!(count_is(&reply, 1000, Node(1)).is_ok());
        assert!(count_is(&reply, 999, Node(1)).is_err());
        assert!(count_is(&Document::new(), 1000, Node(1)).is_err());
    }

    #[test]
    fn a_node_of_0_2_2_does_not_know_the_sql_and_a_new_one_refuses_it_until_all_run_it() {
        assert_eq!(refusal_of("0.2.2"), COMMAND_NOT_FOUND);
        assert_eq!(refusal_of("0.3.0"), COMMAND_NOT_SUPPORTED);
        assert_eq!(refusal_of("0.3.0+pieces"), COMMAND_NOT_SUPPORTED);
    }

    #[test]
    fn the_way_down_runs_to_the_nodes_deadline_without_a_time_limit_of_its_own() {
        let d = way_down_command();
        assert_eq!(d.get("setFeatureCompatibilityVersion"), Some(&Value::from("8.3")));
        assert_eq!(d.get("confirm"), Some(&Value::Boolean(true)));
        assert_eq!(d.get("maxTimeMS"), None);
    }

    #[test]
    fn the_compaction_is_forced_on_every_node_leaders_included() {
        let c = compact("cols");
        assert_eq!(c.get("compact"), Some(&Value::from("cols")));
        assert_eq!(c.get("force"), Some(&Value::Boolean(true)));
    }

    #[test]
    fn the_nodes_are_reached_on_their_published_ports() {
        assert_eq!(addr(Node(3)).to_string(), "127.0.0.1:27333");
    }
}
