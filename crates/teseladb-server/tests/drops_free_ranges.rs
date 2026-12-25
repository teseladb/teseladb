//! Schemas created and dropped one after another on one node, as a run of SQL logic tests does (each file creates its
//! tables and drops them): the ranges the tables were cut into are freed once they are dropped, Group 0 keeps its leader
//! all along, and a small `GROUP BY` over a new table answers in bounded time after hundreds of drops (lane LOAD: on a
//! node with 3 cores the range numbers climbed to about 960 with none freed, Group 0 lost its leader once, a 14-row
//! `GROUP BY` never ended and a drop answered "the range did not answer in time").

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
fn main() {
    cases::main();
}

/// The tests run on Linux only (D-177): elsewhere the program does nothing.
#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
mod cases {
    use std::time::{Duration, Instant};

    use teseladb_io::engine::disk::DiskPlace;
    use teseladb_names::rel::PRODUCT_LOWER;
    use teseladb_server::node::{Node, NodeConfig};

    use crate::common::{READY, config, local, until};
    use crate::procs;
    use crate::ranges::admin;
    use crate::rel_client::{Client, Rows};

    pub fn main() {
        procs::main(
            &[(
                "schemas_created_and_dropped_free_their_ranges_and_leave_the_node_answering",
                schemas_created_and_dropped_free_their_ranges_and_leave_the_node_answering,
            )],
            &[("node", |a| config(a.join.clone()))],
        );
    }

    /// Schemas created and dropped: each one cuts its tables into ranges, about as many numbers as a run of the SQL logic
    /// tests leaves.
    const ROUNDS: usize = 150;
    const TABLES: [&str; 2] = ["a", "b"];
    /// Where each table is cut.
    const CUTS: [&str; 2] = ["(5)", "(10)"];
    const ROWS: usize = 14;
    const CORES: u16 = 3;
    /// The longest a small statement or a drop may take on a node that is not loaded.
    const BOUNDED: Duration = Duration::from_secs(10);
    /// Ranges that may stay over those of the start: the last tables' and a few the catalogs may have cut on the way.
    const SLACK: usize = 6;
    /// How long the dropped tables' ranges have to merge away.
    const FREED_WITHIN: Duration = Duration::from_secs(120);
    /// The mean step of data of a core, in microseconds, that the last rounds may reach whatever the first ones took: a
    /// few times what a step costs on an idle node.
    const STEP_MICROS: u64 = 400;

    /// The ticks and the steps of data of the node's cores so far: how many, and their nanoseconds.
    fn core_work() -> [(u64, u64); 2] {
        use teseladb_stages::Stage;
        [Stage::CoreTick, Stage::CoreDataStep]
            .map(|s| (teseladb_stages::count(s), teseladb_stages::total_nanos(s)))
    }

    /// The mean microseconds of a tick and of a step of data between two readings of [`core_work`].
    fn mean_micros(from: [(u64, u64); 2], to: [(u64, u64); 2]) -> [u64; 2] {
        [0, 1].map(|i| (to[i].1 - from[i].1) / (to[i].0 - from[i].0).max(1) / 1_000)
    }

    /// A `GROUP BY` over the table `a` of a schema, and how long it took.
    fn group_by(c: &mut Client, schema: &str) -> (Rows, Duration) {
        let started = Instant::now();
        let r = c.attempt(&format!("select v, count(*) from {schema}.a group by v order by v"));
        (r, started.elapsed())
    }

    /// Whether core 0 no longer names this node as Group 0's leader: a single voter never loses it.
    fn leaderless(node: &Node) -> u64 {
        let me = node.node_id();
        u64::from(node.roles().0.is_some_and(|(_, leader)| leader != me))
    }

    /// Makes and fills a table of a schema.
    fn make(c: &mut Client, schema: &str, table: &str) {
        c.run(&format!("create table {schema}.{table} (id int primary key, v int)"));
        c.run(&format!(
            "insert into {schema}.{table} select i, i from generate_series(1, {ROWS}) i"
        ));
    }

    fn schemas_created_and_dropped_free_their_ranges_and_leave_the_node_answering() {
        let node = Node::start(
            NodeConfig { cores: Some(CORES), admin_listen: Some(local()), ..config(Vec::new()) },
            DiskPlace::Memory,
            None,
        )
        .unwrap();
        assert!(node.wait_ready(READY));
        let at = node.admin_addr().unwrap().to_string();
        let mut c = Client::of(&node);
        // The nodes free the keys of what is dropped each time they look at their tables.
        c.run("alter system set autovacuum_naptime = 1");
        c.run("select pg_reload_conf()");
        let base = node.ranges().len();
        // After every statement, whether Group 0 still has this node as its leader.
        let mut lost = 0;
        let mut slowest = (Duration::ZERO, Duration::ZERO);
        let mut most = base;
        let mut work = Vec::new();
        for round in 0..ROUNDS {
            if [0, 10, ROUNDS - 10].contains(&round) {
                work.push(core_work());
            }
            let schema = format!("slt_{round}");
            c.run(&format!("create schema {schema}"));
            let before = node.ranges().len();
            for table in TABLES {
                make(&mut c, &schema, table);
                lost += leaderless(&node);
                for cut in CUTS {
                    // A range that is still splitting answers that it is busy.
                    let name = format!("{PRODUCT_LOWER}.{schema}.{table}");
                    until("the cut of a table", || {
                        let r = admin(&at, &["range", "split", "--table", &name, "--at", cut]);
                        (r.0 == 0).then_some(())
                    });
                }
            }
            most = most.max(node.ranges().len()).max(before);
            let (r, took) = group_by(&mut c, &schema);
            lost += leaderless(&node);
            let ranges = node.ranges().len();
            assert_eq!(r.as_ref().map(Vec::len), Ok(ROWS), "round {round}: {r:?}");
            assert!(
                took < BOUNDED,
                "round {round}: the GROUP BY took {took:?} with {ranges} ranges"
            );
            slowest.0 = slowest.0.max(took);
            let started = Instant::now();
            let r = c.attempt(&format!("drop schema {schema} cascade"));
            let took = started.elapsed();
            lost += leaderless(&node);
            assert!(r.is_ok(), "round {round}: drop: {r:?} after {took:?} with {ranges} ranges");
            assert!(took < BOUNDED, "round {round}: the drop took {took:?} with {ranges} ranges");
            slowest.1 = slowest.1.max(took);
        }
        work.push(core_work());
        let (early, late) = (mean_micros(work[0], work[1]), mean_micros(work[2], work[3]));
        // The dropped tables' ranges merge away.
        let deadline = Instant::now() + FREED_WITHIN;
        while node.ranges().len() > base + SLACK && Instant::now() < deadline {
            lost += leaderless(&node);
            std::thread::sleep(Duration::from_millis(200));
        }
        let left = node.ranges().len();
        // A new table after all those drops answers its GROUP BY in bounded time.
        c.run("create schema fresh");
        make(&mut c, "fresh", "a");
        let (r, took) = group_by(&mut c, "fresh");
        let seen = format!(
            "{base} ranges at the start, {most} at most, {left} left {FREED_WITHIN:?} after the last drop; slowest \
             GROUP BY {:?}, slowest drop {:?}; the new table's GROUP BY {took:?}; {lost} samples without this node as \
             Group 0's leader; mean tick and step of data {early:?} µs over the first 10 rounds, {late:?} µs over the \
             last 10",
            slowest.0, slowest.1,
        );
        assert!(most >= base + TABLES.len() * CUTS.len(), "the tables were not cut: {seen}");
        assert_eq!(r.as_ref().map(Vec::len), Ok(ROWS), "{seen}: {r:?}");
        assert!(took < BOUNDED, "{seen}");
        assert!(left <= base + SLACK, "the dropped tables' ranges were not freed: {seen}");
        assert_eq!(lost, 0, "Group 0 lost its leader: {seen}");
        // The cores' steps do not grow with what came and went.
        assert!(late[1] <= (4 * early[1]).max(STEP_MICROS), "the cores' steps grew: {seen}");
        node.stop();
    }
}
