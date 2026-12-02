//! Many collections made and filled one after another in one database, as a file of SQL logic tests does
//! (aggregate.slt makes about 240 tables, each one created, filled at once and read): every insert and every read
//! answers in bounded time, none is lost, while the partitions of the collections made before are still being cut
//! into ranges and moved to their cores (lane STOR: on a node of 3 cores inserts answered "the range did not answer in
//! time", "the range is overloaded" and "the range's leader is not reachable", later reads saw the tables empty, a
//! `COUNT` hung 304 s and the file took 33 minutes).

#[cfg(target_os = "linux")]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;

#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use common::{Client, DataDir, READY, batch, config, docs, ok, wait_sql_ready_with};
#[cfg(target_os = "linux")]
use teseladb_bson::{Document, Value};
#[cfg(target_os = "linux")]
use teseladb_io::engine::disk::DiskPlace;
#[cfg(target_os = "linux")]
use teseladb_server::node::{Node, NodeConfig};

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[(
            "collections_made_and_filled_in_a_row_answer_every_insert_and_read_in_bounded_time",
            collections_made_and_filled_in_a_row_answer_every_insert_and_read_in_bounded_time,
        )],
        &[("node", |a| config(a.join.clone()))],
    );
}

/// The collections made in a row: as many as aggregate.slt makes.
#[cfg(target_os = "linux")]
const TABLES: usize = 240;
/// The rows each one is filled with.
#[cfg(target_os = "linux")]
const ROWS: i32 = 5;
/// The node's cores: as many partitions for each new collection.
#[cfg(target_os = "linux")]
const CORES: u16 = 3;
/// The longest a create, an insert of a few rows or a count over them may take on a node that is not loaded.
#[cfg(target_os = "linux")]
const BOUNDED: Duration = Duration::from_secs(5);

/// The ticks and the steps of data of the node's cores so far: how many, and their nanoseconds.
#[cfg(target_os = "linux")]
fn core_work() -> [(u64, u64); 2] {
    use teseladb_stages::Stage;
    [Stage::CoreTick, Stage::CoreDataStep]
        .map(|s| (teseladb_stages::count(s), teseladb_stages::total_nanos(s)))
}

/// The mean microseconds of a tick and of a step of data between two readings of [`core_work`].
#[cfg(target_os = "linux")]
fn mean_micros(from: [(u64, u64); 2], to: [(u64, u64); 2]) -> [u64; 2] {
    [0, 1].map(|i| (to[i].1 - from[i].1) / (to[i].0 - from[i].0).max(1) / 1_000)
}

/// How long the test waits for an answer before it calls the node stuck.
#[cfg(target_os = "linux")]
const STUCK: Duration = Duration::from_secs(60);

/// Runs `cmd` and gives its answer, or `None` if none came within [`STUCK`], and how long it took.
#[cfg(target_os = "linux")]
fn timed(c: &mut Client, db: &str, cmd: Document) -> (Option<Document>, Duration) {
    use std::io::Read;
    use teseladb_bson::RawDoc;
    use teseladb_wire::msg::{HEADER_LEN, Header};
    let started = Instant::now();
    c.send(db, cmd);
    let mut h = [0u8; HEADER_LEN];
    if c.s.read_exact(&mut h).is_err() {
        return (None, started.elapsed());
    }
    let header = Header::parse(&h);
    let mut rest = vec![0u8; header.length as usize - HEADER_LEN];
    if c.s.read_exact(&mut rest).is_err() {
        return (None, started.elapsed());
    }
    let r = Document::from(RawDoc::from_bytes(&rest[5..]).unwrap());
    (Some(r), started.elapsed())
}

/// Writes the node's log lines to the file `TESELADB_TABLES_LOG` names, if it names one, every 100 ms until the
/// flag it gives is set: a node started in a test process has no logger of its own, and its lines say where a
/// slow step waited.
#[cfg(target_os = "linux")]
fn drain_log()
-> (std::sync::Arc<std::sync::atomic::AtomicBool>, Option<std::thread::JoinHandle<()>>) {
    use teseladb_server::log::{Format, Level, Logger, drain};
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let Ok(path) = std::env::var("TESELADB_TABLES_LOG") else { return (stop, None) };
    let done = stop.clone();
    let writer = std::thread::spawn(move || {
        let file = std::fs::File::create(path).unwrap();
        let log = Logger::new(Level::Info, Format::Text, Box::new(file));
        while !done.load(std::sync::atomic::Ordering::Relaxed) {
            drain(&log);
            std::thread::sleep(Duration::from_millis(100));
        }
        drain(&log);
        log.flush();
    });
    (stop, Some(writer))
}

/// Whether `r` is the answer of a count of `rows` rows.
#[cfg(target_os = "linux")]
fn counted(r: &Document, rows: i32) -> bool {
    ok(r)
        && batch(r, "firstBatch").first().is_some_and(|row| match row {
            Value::Document(d) => {
                matches!(d.get("n"), Some(Value::Int64(n)) if *n == i64::from(rows))
            }
            _ => false,
        })
}

/// What the commands of the test saw.
#[cfg(target_os = "linux")]
struct Seen {
    /// The slowest create, insert and count, with the table they were for.
    slowest: [(Duration, usize); 3],
    failed: Vec<String>,
    /// A command got no answer: the connection is out of step, and the node is stuck.
    stuck: bool,
}

#[cfg(target_os = "linux")]
impl Seen {
    /// Runs step `i` (0 create, 1 insert, 2 count) of table `t`, `cmd`, which answers right if `right` says so.
    fn run(
        &mut self,
        c: &mut Client,
        (t, i): (usize, usize),
        cmd: Document,
        right: impl Fn(&Document) -> bool,
    ) {
        let before = teseladb_server::backend::retry_counts();
        let (r, took) = timed(c, DB, cmd);
        let retries: Vec<(&str, u64)> = teseladb_server::backend::RETRY_REASONS
            .iter()
            .zip(teseladb_server::backend::retry_counts().iter().zip(before))
            .map(|(why, (after, before))| (*why, after - before))
            .filter(|(_, n)| *n > 0)
            .collect();
        if took > self.slowest[i].0 {
            self.slowest[i] = (took, t);
        }
        if !r.as_ref().is_some_and(right) || took > BOUNDED {
            let wall = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis();
            self.failed.push(format!(
                "table {t}, step {i}, {took:?}, ended at {wall} ms, retries {retries:?}: {r:?}"
            ));
        }
        self.stuck |= r.is_none();
    }
}

/// The database of the tables.
#[cfg(target_os = "linux")]
const DB: &str = "slt_aggregate";
/// How long the partitions of every table may take to be cut into ranges of their own and moved to their cores
/// while the tables are used.
#[cfg(target_os = "linux")]
const SETTLED_WITHIN: Duration = Duration::from_secs(600);

#[cfg(target_os = "linux")]
fn collections_made_and_filled_in_a_row_answer_every_insert_and_read_in_bounded_time() {
    let dir = DataDir::new("tables-in-a-row");
    let node = Node::start(
        NodeConfig { cores: Some(CORES), ..config(Vec::new()) },
        DiskPlace::Files(dir.0.clone()),
        None,
    )
    .unwrap();
    assert!(node.wait_ready(READY));
    let mut c = Client::new(&node);
    wait_sql_ready_with(&mut c);
    c.s.set_read_timeout(Some(STUCK)).unwrap();
    // New collections are spread over partitions once the node's first ticks with Group 0 say every node does it
    // (D-186): until then a collection is one range, and none moves between cores.
    let base = common::until("the routing table", || Some(node.ranges().len()).filter(|n| *n > 0));
    let mut probes = 0;
    common::until("new collections spread over partitions", || {
        probes += 1;
        let r = c.run("probe", Document::new().with("create", format!("p{probes}")));
        assert!(ok(&r), "{r:?}");
        std::thread::sleep(Duration::from_millis(200));
        (node.ranges().len() > base).then_some(())
    });
    let drained = drain_log();
    let started = Instant::now();
    let first = core_work();
    let mut seen = Seen { slowest: [(Duration::ZERO, 0); 3], failed: Vec::new(), stuck: false };
    let count = |t: usize| {
        Document::new().with("sql", format!("SELECT count(*) AS n FROM \"slt_store_t{t}\""))
    };
    // Each table made, filled and counted at once, as a file of SQL logic tests does.
    for t in 0..TABLES {
        let name = format!("slt_store_t{t}");
        seen.run(&mut c, (t, 0), Document::new().with("create", name.as_str()), ok);
        let insert = Document::new().with("insert", name.as_str()).with("documents", docs(0..ROWS));
        seen.run(&mut c, (t, 1), insert, ok);
        seen.run(&mut c, (t, 2), count(t), |r| counted(r, ROWS));
        if seen.stuck {
            break;
        }
    }
    let made = started.elapsed();
    // Then used again, a row more each pass, while their partitions are cut into ranges and moved to their cores,
    // until every partition has its range and no range moves.
    let spread = base + TABLES * usize::from(CORES);
    let mut rows = ROWS;
    let mut settled = None;
    while !seen.stuck && settled.is_none() && started.elapsed() < SETTLED_WITHIN {
        for t in 0..TABLES {
            let name = format!("slt_store_t{t}");
            let insert = Document::new()
                .with("insert", name.as_str())
                .with("documents", docs(rows..rows + 1));
            seen.run(&mut c, (t, 1), insert, ok);
            seen.run(&mut c, (t, 2), count(t), |r| counted(r, rows + 1));
            if seen.stuck {
                break;
            }
        }
        rows += 1;
        let (begun, ended) = teseladb_server::relocations::range_moves();
        if node.ranges().len() >= spread && begun == ended {
            settled = Some(started.elapsed());
        }
    }
    let work = mean_micros(first, core_work());
    let (begun, ended) = teseladb_server::relocations::range_moves();
    let Seen { slowest, failed, stuck } = seen;
    let report = format!(
        "{TABLES} tables made in {made:?}, every partition in its range at {settled:?} after {} passes; slowest \
         create {:?}, insert {:?}, count {:?} (duration, table); {} ranges, {begun} steps of core changes begun and \
         {ended} ended; mean tick and step of data {work:?} µs; {} failures",
        rows - ROWS,
        slowest[0],
        slowest[1],
        slowest[2],
        node.ranges().len(),
        failed.len(),
    );
    drained.0.store(true, std::sync::atomic::Ordering::Relaxed);
    if let Some(writer) = drained.1 {
        writer.join().unwrap();
    }
    // What it saw, where the caller asks for it (a run only shows a test's output when it fails).
    if let Ok(path) = std::env::var("TESELADB_TABLES_REPORT") {
        std::fs::write(path, format!("{report}\n{}", failed.join("\n"))).unwrap();
    }
    assert!(failed.is_empty(), "{report}: first failures {:?}", &failed[..failed.len().min(5)]);
    assert!(!stuck, "{report}");
    assert!(
        settled.is_some(),
        "the partitions were not all cut and moved within {SETTLED_WITHIN:?}: {report}"
    );
    node.stop();
}

#[cfg(not(target_os = "linux"))]
fn main() {}
