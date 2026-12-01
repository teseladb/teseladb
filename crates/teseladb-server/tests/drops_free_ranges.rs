//! Databases created and dropped one after another on one node, as a run of SQL logic tests does (each file
//! creates a database with its tables and drops it): the ranges the collections' partitions were cut into are
//! freed once they are dropped, Group 0 keeps its leader all along, and a small `GROUP BY` over a new collection
//! answers in bounded time after hundreds of drops (lane LOAD: on a node with 3 cores the range numbers climbed
//! to about 960 with none freed, Group 0 lost its leader once, a 14-row `GROUP BY` never ended and
//! `dropDatabase` answered "the range did not answer in time").

#[cfg(target_os = "linux")]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;

#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use common::{Client, READY, batch, config, docs, ok, wait_sql_ready_with};
#[cfg(target_os = "linux")]
use teseladb_bson::Document;
#[cfg(target_os = "linux")]
use teseladb_io::engine::disk::DiskPlace;
#[cfg(target_os = "linux")]
use teseladb_server::node::{Node, NodeConfig};

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[(
            "databases_created_and_dropped_free_their_ranges_and_leave_the_node_answering",
            databases_created_and_dropped_free_their_ranges_and_leave_the_node_answering,
        )],
        &[("node", |a| config(a.join.clone()))],
    );
}

/// Databases created and dropped: each one cuts `TABLES` collections of `CORES` partitions into ranges of their
/// own, as many as a run of the SQL logic tests leaves (about 960 range numbers).
#[cfg(target_os = "linux")]
const ROUNDS: usize = 150;
#[cfg(target_os = "linux")]
const TABLES: [&str; 2] = ["a", "b"];
/// The node's cores: as many partitions for each new collection.
#[cfg(target_os = "linux")]
const CORES: u16 = 3;
/// The longest a small statement or a drop may take on a node that is not loaded.
#[cfg(target_os = "linux")]
const BOUNDED: Duration = Duration::from_secs(10);
/// The ranges a node may have more than when it started once every database was dropped: the one left after the
/// last collection's partitions and a few the node's own collections may have cut on the way.
#[cfg(target_os = "linux")]
const SLACK: usize = 6;
/// How long the dropped collections' ranges have to merge away.
#[cfg(target_os = "linux")]
const FREED_WITHIN: Duration = Duration::from_secs(120);

/// The mean step of data of a core, in microseconds, that the last rounds may reach whatever the first ones
/// took: a few times what a step costs on an idle node.
#[cfg(target_os = "linux")]
const STEP_MICROS: u64 = 400;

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

/// A `GROUP BY` of 14 rows over `db.a`: its 14 groups, and how long it took.
#[cfg(target_os = "linux")]
fn group_by(c: &mut Client, db: &str) -> (Document, Duration) {
    let started = Instant::now();
    let sql = "SELECT v, count(*) AS n FROM a GROUP BY v ORDER BY v";
    let r = c.run(db, Document::new().with("sql", sql));
    (r, started.elapsed())
}

/// The collection numbers of tenant 0 that a range of the node starts at.
#[cfg(target_os = "linux")]
fn range_starts(node: &Node) -> std::collections::BTreeSet<u32> {
    let collection = |start: &[u8]| {
        let data = start.first() == Some(&teseladb_keys::space::DATA) && start.len() == 9;
        let word =
            |i: usize| start.get(i..i + 4).and_then(|w| w.try_into().ok()).map(u32::from_be_bytes);
        data.then(|| word(1).filter(|t| *t == 0).and(word(5))).flatten()
    };
    node.ranges().iter().filter_map(|e| collection(&e.start)).collect()
}

/// Waits until the partitions of the collections a round created, the last `TABLES × CORES` numbers above
/// `before`, each start a range of their own, as they do while a file of SQL logic tests runs; the last one.
#[cfg(target_os = "linux")]
fn partitions_cut(node: &Node, before: u32) -> u32 {
    let spread = u32::try_from(TABLES.len()).unwrap() * u32::from(CORES);
    common::until("the partitions of the round's collections each in a range", || {
        let starts = range_starts(node);
        let last = *starts.last()?;
        let all = last > before
            && ((last + 1).saturating_sub(spread)..=last).all(|n| starts.contains(&n));
        all.then_some(last)
    })
}

/// Whether core 0 no longer names this node as Group 0's leader: a single voter never loses it.
#[cfg(target_os = "linux")]
fn leaderless(node: &Node) -> u64 {
    let me = node.node_id();
    u64::from(node.roles().0.is_some_and(|(_, leader)| leader != me))
}

#[cfg(target_os = "linux")]
fn databases_created_and_dropped_free_their_ranges_and_leave_the_node_answering() {
    let node = Node::start(
        NodeConfig { cores: Some(CORES), ..config(Vec::new()) },
        DiskPlace::Memory,
        None,
    )
    .unwrap();
    assert!(node.wait_ready(READY));
    let mut c = Client::new(&node);
    wait_sql_ready_with(&mut c);
    let base = common::until("the routing table", || Some(node.ranges().len()).filter(|n| *n > 0));
    // After every command, whether Group 0 still has this node as its leader.
    let mut lost = 0;
    let mut slowest = (Duration::ZERO, Duration::ZERO);
    let mut most = base;
    let mut work = Vec::new();
    // The last partition the rounds' collections were cut at.
    let mut last = 0;
    for round in 0..ROUNDS {
        if [0, 10, ROUNDS - 10].contains(&round) {
            work.push(core_work());
        }
        let db = format!("slt_{round}");
        for t in TABLES {
            // Created as the SQL logic tests create their tables: spread over a partition per core.
            let r = c.run(&db, Document::new().with("create", t));
            assert!(ok(&r), "round {round}, create {t}: {r:?}");
            let r = c.run(&db, Document::new().with("insert", t).with("documents", docs(0..14)));
            assert!(ok(&r), "round {round}, insert into {t}: {r:?}");
            lost += leaderless(&node);
        }
        last = partitions_cut(&node, last);
        let (r, took) = group_by(&mut c, &db);
        lost += leaderless(&node);
        assert_eq!(batch(&r, "firstBatch").len(), 14, "round {round}: {r:?}");
        let ranges = node.ranges().len();
        assert!(took < BOUNDED, "round {round}: the GROUP BY took {took:?} with {ranges} ranges");
        slowest.0 = slowest.0.max(took);
        most = most.max(ranges);
        let started = Instant::now();
        let r = c.run(&db, Document::new().with("dropDatabase", 1));
        let took = started.elapsed();
        lost += leaderless(&node);
        assert!(ok(&r), "round {round}: dropDatabase: {r:?} after {took:?} with {ranges} ranges");
        assert!(took < BOUNDED, "round {round}: dropDatabase took {took:?} with {ranges} ranges");
        slowest.1 = slowest.1.max(took);
    }
    work.push(core_work());
    let (early, late) = (mean_micros(work[0], work[1]), mean_micros(work[2], work[3]));
    // The dropped collections' ranges merge away.
    let deadline = Instant::now() + FREED_WITHIN;
    while node.ranges().len() > base + SLACK && Instant::now() < deadline {
        lost += leaderless(&node);
        std::thread::sleep(Duration::from_millis(200));
    }
    let left = node.ranges().len();
    // A new collection after all those drops answers its GROUP BY in bounded time.
    let r = c.run("fresh", Document::new().with("create", "a"));
    assert!(ok(&r), "{r:?}");
    let r = c.run("fresh", Document::new().with("insert", "a").with("documents", docs(0..14)));
    assert!(ok(&r), "{r:?}");
    let (r, took) = group_by(&mut c, "fresh");
    let seen = format!(
        "{base} ranges at the start, {most} at most, {left} left {FREED_WITHIN:?} after the last drop; slowest GROUP \
         BY {:?}, slowest dropDatabase {:?}; the new collection's GROUP BY {took:?}; {lost} samples without this \
         node as Group 0's leader; mean tick and step of data {early:?} µs over the first 10 rounds, {late:?} µs \
         over the last 10",
        slowest.0, slowest.1,
    );
    // What it saw, where the caller asks for it (the runs only show a test's output when it fails).
    if let Ok(path) = std::env::var("TESELADB_DROPS_REPORT") {
        std::fs::write(path, &seen).unwrap();
    }
    assert_eq!(batch(&r, "firstBatch").len(), 14, "{seen}: {r:?}");
    assert!(took < BOUNDED, "{seen}");
    assert!(left <= base + SLACK, "the dropped collections' ranges were not freed: {seen}");
    assert_eq!(lost, 0, "Group 0 lost its leader: {seen}");
    // The cores' steps do not grow with what came and went: each GC threshold handed cut every
    // threshold entry by every clearing the LSM kept, 27 to 799 µs a step over the run.
    assert!(late[1] <= (4 * early[1]).max(STEP_MICROS), "the cores' steps grew: {seen}");
    node.stop();
}

#[cfg(not(target_os = "linux"))]
fn main() {}
