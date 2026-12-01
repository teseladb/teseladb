//! The MQL load and its indicators. A background writer inserts through every node that is up
//! during the whole upgrade, as the applications of a cluster do; at every step the cluster is
//! held still for a window in which each node runs a closed loop of an insert, a read by `_id`, a
//! count and a `$group`, and nothing may fail, neither there nor in the background.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use teseladb_bson::{Document, Value};

use crate::client::{Client, Reply, number};

/// The database and collection of the load.
pub const DB: &str = "up";
/// The collection the background writer fills.
pub const DOCS: &str = "docs";
/// How long a connection attempt waits.
const CONNECT: Duration = Duration::from_secs(2);
/// The pause of the writer after a failure, while a node restarts or a leader is elected.
const BACKOFF: Duration = Duration::from_millis(200);

/// What the background writer did: its acknowledged inserts and its failures, by node.
#[derive(Default)]
pub struct Tally {
    /// Inserts acknowledged by a majority.
    pub acked: AtomicU64,
    /// Failures, each with its node and message, in order.
    pub failures: Mutex<Vec<(u8, String)>>,
}

/// The background writer: it inserts into [`DOCS`] through the nodes `up` says are up, in turn.
pub struct Writer {
    stop: Arc<AtomicBool>,
    /// The nodes it writes through: a node being replaced is taken out first.
    pub up: Arc<Mutex<BTreeMap<u8, SocketAddr>>>,
    /// What it did.
    pub tally: Arc<Tally>,
    handle: Option<JoinHandle<()>>,
}

impl Writer {
    /// Starts it over `nodes`, numbering its documents from `first`.
    pub fn start(nodes: BTreeMap<u8, SocketAddr>, first: i64) -> Writer {
        let stop = Arc::new(AtomicBool::new(false));
        let up = Arc::new(Mutex::new(nodes));
        let tally = Arc::new(Tally::default());
        let (s, u, t) = (stop.clone(), up.clone(), tally.clone());
        let handle = std::thread::spawn(move || write_until(&s, &u, &t, first));
        Writer { stop, up, tally, handle: Some(handle) }
    }

    /// Takes `node` out of the nodes it writes through, or puts it back at `addr`.
    pub fn set(&self, node: u8, addr: Option<SocketAddr>) {
        let mut up = self.up.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        match addr {
            Some(a) => up.insert(node, a),
            None => up.remove(&node),
        };
    }

    /// Its failures so far.
    pub fn failures(&self) -> usize {
        self.tally.failures.lock().map_or(0, |f| f.len())
    }

    /// Stops it and waits for it.
    pub fn stop(mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// `DuplicateKey`.
const DUPLICATE_KEY: i32 = 11000;

/// Whether a refusal with `code` of the insert of a document says an earlier attempt wrote it: a
/// node stopped or a connection dropped after the insert applied and before its reply, and the
/// retry (`retried`) finds its `_id` taken. A duplicate at the first attempt is a failure.
fn already_written(code: i32, retried: bool) -> bool {
    retried && code == DUPLICATE_KEY
}

fn write_until(stop: &AtomicBool, up: &Mutex<BTreeMap<u8, SocketAddr>>, tally: &Tally, first: i64) {
    let mut clients: BTreeMap<u8, Client> = BTreeMap::new();
    let mut id = first;
    let mut turn = 0usize;
    // Whether an attempt to insert `id` failed already, its outcome unknown.
    let mut retried = false;
    while !stop.load(Ordering::Acquire) {
        let nodes: Vec<(u8, SocketAddr)> =
            up.lock().map(|u| u.iter().map(|(k, a)| (*k, *a)).collect()).unwrap_or_default();
        if nodes.is_empty() {
            std::thread::sleep(BACKOFF);
            continue;
        }
        turn = turn.wrapping_add(1);
        let (node, addr) = nodes[turn % nodes.len()];
        clients.retain(|k, _| nodes.iter().any(|(n, _)| n == k));
        if let std::collections::btree_map::Entry::Vacant(e) = clients.entry(node) {
            match Client::connect(addr, CONNECT) {
                Ok(c) => {
                    e.insert(c);
                }
                Err(why) => {
                    fail(tally, node, why);
                    continue;
                }
            }
        }
        let Some(c) = clients.get_mut(&node) else { continue };
        match c.run(DB, insert(DOCS, id)) {
            Ok(Reply::Ok(_)) => {
                tally.acked.fetch_add(1, Ordering::Relaxed);
                id += 1;
                retried = false;
            }
            Ok(Reply::Failed(code, _)) if already_written(code, retried) => {
                tally.acked.fetch_add(1, Ordering::Relaxed);
                id += 1;
                retried = false;
            }
            Ok(Reply::Failed(code, msg)) => {
                retried = true;
                fail(tally, node, format!("{code}: {msg}"));
            }
            Err(why) => {
                retried = true;
                clients.remove(&node);
                fail(tally, node, why);
            }
        }
    }
}

fn fail(tally: &Tally, node: u8, why: String) {
    if let Ok(mut f) = tally.failures.lock() {
        f.push((node, why));
    }
    std::thread::sleep(BACKOFF);
}

/// An insert of document `id` into `coll`, acknowledged by a majority.
pub fn insert(coll: &str, id: i64) -> Document {
    let doc = Document::new()
        .with("_id", id)
        .with("k", id % 100)
        .with("s", "a value long enough to fill a block over a few thousand documents")
        .with("o", Document::new().with("a", id % 7).with("b", "nested"));
    Document::new()
        .with("insert", coll)
        .with("documents", vec![Value::from(doc)])
        .with("writeConcern", Document::new().with("w", "majority"))
}

/// What a node did in a window of the closed loop.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Indicators {
    /// Rounds of the loop per second (an insert, a read, a count and a `$group` each).
    pub rounds_per_sec: f64,
    /// The slowest round, in milliseconds.
    pub worst_ms: f64,
}

/// The closed loop on the node at `addr` for `window`, writing into `coll` from `first`: its
/// indicators, or the first failure.
pub fn indicators(
    addr: SocketAddr,
    coll: &str,
    first: i64,
    window: Duration,
) -> Result<Indicators, String> {
    let mut c = Client::connect(addr, CONNECT)?;
    let started = Instant::now();
    let (mut rounds, mut worst) = (0u32, Duration::ZERO);
    while started.elapsed() < window {
        let at = Instant::now();
        let id = first + i64::from(rounds);
        c.ok(DB, insert(coll, id))?;
        let found = c.ok(
            DB,
            Document::new()
                .with("find", coll)
                .with("filter", Document::new().with("_id", id))
                .with("readConcern", Document::new().with("level", "majority")),
        )?;
        let batch = match found.get("cursor") {
            Some(Value::Document(cur)) => match cur.get("firstBatch") {
                Some(Value::Array(b)) => b.len(),
                _ => 0,
            },
            _ => 0,
        };
        if batch != 1 {
            return Err(format!("document {id} written and not read back"));
        }
        let count = c.ok(DB, Document::new().with("count", coll))?;
        if number(&count, "n").is_none_or(|n| n <= i64::from(rounds)) {
            return Err(format!("a count below the {} documents written", rounds + 1));
        }
        let group = Document::new().with(
            "$group",
            Document::new().with("_id", "$k").with("n", Document::new().with("$sum", 1)),
        );
        c.ok(
            DB,
            Document::new()
                .with("aggregate", coll)
                .with("pipeline", vec![Value::from(group)])
                .with("cursor", Document::new()),
        )?;
        rounds += 1;
        worst = worst.max(at.elapsed());
    }
    let secs = started.elapsed().as_secs_f64();
    Ok(Indicators { rounds_per_sec: f64::from(rounds) / secs, worst_ms: worst.as_secs_f64() * 1e3 })
}

/// The ranks (0 the fastest) at which the nodes of a step fall below `ratio` of the baseline's
/// node of the same rank. A node that leads the ranges answers about twice the rounds of one that
/// forwards to the leader, and leaders move whenever a node restarts: the cluster is compared
/// rank by rank, not node by node.
pub fn slower_ranks(now: &[Indicators], baseline: &[Indicators], ratio: f64) -> Vec<usize> {
    let by_speed = |v: &[Indicators]| {
        let mut s: Vec<Indicators> = v.to_vec();
        s.sort_by(|a, b| b.rounds_per_sec.total_cmp(&a.rounds_per_sec));
        s
    };
    let (now, baseline) = (by_speed(now), by_speed(baseline));
    now.iter()
        .zip(&baseline)
        .enumerate()
        .filter(|(_, (n, b))| !keeps_up(**n, **b, ratio))
        .map(|(rank, _)| rank)
        .collect()
}

/// Whether `now` keeps up with `baseline`: at least `ratio` of its rounds per second.
pub fn keeps_up(now: Indicators, baseline: Indicators, ratio: f64) -> bool {
    now.rounds_per_sec >= baseline.rounds_per_sec * ratio
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_insert_waits_for_a_majority_and_writes_one_nested_document() {
        let cmd = insert("c", 42);
        assert_eq!(cmd.get("insert"), Some(&Value::from("c")));
        let Some(Value::Array(docs)) = cmd.get("documents") else { panic!() };
        let Some(Value::Document(d)) = docs.first() else { panic!() };
        assert_eq!((d.get("_id"), d.get("k")), (Some(&Value::Int64(42)), Some(&Value::Int64(42))));
        assert!(matches!(d.get("o"), Some(Value::Document(_))));
        let Some(Value::Document(wc)) = cmd.get("writeConcern") else { panic!() };
        assert_eq!(wc.get("w"), Some(&Value::from("majority")));
    }

    #[test]
    fn a_retried_insert_found_written_counts_as_acknowledged_and_a_first_duplicate_fails() {
        assert!(already_written(DUPLICATE_KEY, true));
        assert!(!already_written(DUPLICATE_KEY, false));
        assert!(!already_written(91, true));
    }

    #[test]
    fn the_cluster_keeps_up_rank_by_rank_wherever_the_leaders_moved() {
        let i = |r| Indicators { rounds_per_sec: r, worst_ms: 10.0 };
        let base = [i(63.2), i(34.4), i(37.4)];
        // The leader moved from node 1 to node 2: the same cluster, other nodes fast.
        assert_eq!(slower_ranks(&[i(31.9), i(63.3), i(37.0)], &base, 0.5), Vec::<usize>::new());
        // Every node at half its rank's speed or less.
        assert_eq!(slower_ranks(&[i(28.3), i(17.0), i(15.0)], &base, 0.5), vec![0, 1, 2]);
        // Only the fastest node fell.
        assert_eq!(slower_ranks(&[i(30.0), i(30.0), i(30.0)], &base, 0.5), vec![0]);
    }

    #[test]
    fn a_node_keeps_up_with_the_ratio_of_its_baseline() {
        let base = Indicators { rounds_per_sec: 100.0, worst_ms: 10.0 };
        let now = |r| Indicators { rounds_per_sec: r, worst_ms: 10.0 };
        assert!(keeps_up(now(60.0), base, 0.5));
        assert!(!keeps_up(now(40.0), base, 0.5));
    }
}
