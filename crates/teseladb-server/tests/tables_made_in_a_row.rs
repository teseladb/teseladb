//! Many tables made and filled one after another in one database, as a file of SQL logic tests does
//! (aggregate.slt makes about 240 tables, each one created, filled at once and read): every insert and every read
//! answers in bounded time, none is lost, while the tables made before are still being cut into ranges and moved to
//! other cores (lane STOR: on a node of 3 cores inserts answered "the range did not answer in time", "the range is
//! overloaded" and "the range's leader is not reachable", later reads saw the tables empty, a `COUNT` hung 304 s and
//! the file took 33 minutes).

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
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread::{self, JoinHandle};
    use std::time::{Duration, Instant};

    use teseladb_io::engine::disk::DiskPlace;
    use teseladb_server::node::{Node, NodeConfig};

    use crate::common::{DataDir, READY, config, local};
    use crate::procs;
    use crate::ranges::{self, admin, whole};
    use crate::rel_client::{Client, Rows};

    pub fn main() {
        procs::main(
            &[(
                "tables_made_and_filled_in_a_row_answer_every_insert_and_read_in_bounded_time",
                tables_made_and_filled_in_a_row_answer_every_insert_and_read_in_bounded_time,
            )],
            &[("node", |a| config(a.join.clone()))],
        );
    }

    /// The tables made in a row: as many as aggregate.slt makes.
    const TABLES: usize = 240;
    /// The rows each one is filled with.
    const ROWS: usize = 5;
    const CORES: u16 = 3;
    /// The longest a create, an insert of a few rows or a count over them may take on a node that is not loaded.
    const BOUNDED: Duration = Duration::from_secs(5);
    /// How long the ranges of every table may take to be cut and moved while the tables are used.
    const SETTLED_WITHIN: Duration = Duration::from_secs(600);
    /// The passes over every table that follow the last cut.
    const PASSES: usize = 3;

    /// The mean microseconds of a tick and of a step of data of the node's cores so far.
    fn mean_micros() -> [u64; 2] {
        use teseladb_stages::{Stage, count, total_nanos};
        [Stage::CoreTick, Stage::CoreDataStep].map(|s| total_nanos(s) / count(s).max(1) / 1_000)
    }

    /// What the statements of the test saw.
    #[derive(Default)]
    struct Seen {
        /// The slowest create, insert and count, with the table they were for.
        slowest: [(Duration, usize); 3],
        failed: Vec<String>,
    }

    impl Seen {
        /// Runs step `i` (0 create, 1 insert, 2 count) of table `t`, which answers right if `right` says so.
        fn run(
            &mut self,
            c: &mut Client,
            (t, i): (usize, usize),
            text: &str,
            right: impl Fn(&Rows) -> bool,
        ) {
            let started = Instant::now();
            let r = c.attempt(text);
            let took = started.elapsed();
            self.slowest[i] = self.slowest[i].max((took, t));
            if !right(&r) || took > BOUNDED {
                self.failed.push(format!("table {t}, step {i}, {took:?}: {r:?}"));
            }
        }

        fn insert(&mut self, c: &mut Client, t: usize, from: usize, to: usize) {
            let text = format!("insert into t{t} select i, i from generate_series({from}, {to}) i");
            self.run(c, (t, 1), &text, Result::is_ok);
        }

        fn count(&mut self, c: &mut Client, t: usize, rows: usize) {
            let text = format!("select count(*) from t{t}");
            self.run(c, (t, 2), &text, |r| *r == Ok(vec![vec![rows.to_string()]]));
        }
    }

    /// Cuts each table that `made` names in one range per core and moves them to the core that is their turn, while the
    /// test goes on with the tables; how many tables it cut, once `stop` is set or all are.
    fn cutter(at: String, stop: Arc<AtomicBool>) -> JoinHandle<usize> {
        thread::spawn(move || {
            let mut cut = 0;
            while cut < TABLES && !stop.load(Ordering::Acquire) {
                let name = format!("t{cut}");
                // A table not made yet, or a range that is still splitting, is asked for again.
                let done = ["(2)", "(4)"].iter().all(|key| {
                    let has = ranges::bounds_of_table(&at, &name).is_ok_and(|all| {
                        all.iter().any(|[start, _]| start.as_deref() == Some(*key))
                    });
                    let ask = ["range", "split", "--table", &whole(&name), "--at", *key];
                    has || admin(&at, &ask).0 == 0
                });
                if !done {
                    thread::sleep(Duration::from_millis(20));
                    continue;
                }
                for (i, id) in ranges::of_table(&at, &name).unwrap_or_default().iter().enumerate() {
                    let core = u16::try_from(i).unwrap() % CORES;
                    // One already there, or that is moving, says so: the test looks at the moves it began.
                    let _ = ranges::relocate(&at, *id, core);
                }
                cut += 1;
            }
            cut
        })
    }

    fn tables_made_and_filled_in_a_row_answer_every_insert_and_read_in_bounded_time() {
        let dir = DataDir::new("tables-in-a-row");
        let node = Node::start(
            NodeConfig { cores: Some(CORES), admin_listen: Some(local()), ..config(Vec::new()) },
            DiskPlace::Files(dir.0.clone()),
            None,
        )
        .unwrap();
        assert!(node.wait_ready(READY));
        let mut c = Client::of(&node);
        let base = node.ranges().len();
        let stop = Arc::new(AtomicBool::new(false));
        let cutting = cutter(node.admin_addr().unwrap().to_string(), stop.clone());
        let started = Instant::now();
        let mut seen = Seen::default();
        // Each table made, filled and counted at once, as a file of SQL logic tests does.
        for t in 0..TABLES {
            let create = format!("create table t{t} (id int primary key, v int)");
            seen.run(&mut c, (t, 0), &create, Result::is_ok);
            seen.insert(&mut c, t, 1, ROWS);
            seen.count(&mut c, t, ROWS);
        }
        let made = started.elapsed();
        // Then used again, a row more each pass, while they are cut into ranges and moved, until every one is and no
        // range moves.
        let (mut rows, mut calm) = (ROWS, 0);
        while calm < PASSES && started.elapsed() < SETTLED_WITHIN {
            let settled = cutting.is_finished() && {
                let (begun, ended) = teseladb_server::relocations::range_moves();
                begun == ended
            };
            calm = if settled { calm + 1 } else { 0 };
            rows += 1;
            for t in 0..TABLES {
                seen.insert(&mut c, t, rows, rows);
                seen.count(&mut c, t, rows);
            }
        }
        stop.store(true, Ordering::Release);
        let cut = cutting.join().unwrap();
        let (begun, ended) = teseladb_server::relocations::range_moves();
        let Seen { slowest, failed } = seen;
        let report = format!(
            "{TABLES} tables made in {made:?}, {cut} cut after {:?} and {} passes; slowest create {:?}, insert {:?}, \
             count {:?} (duration, table); {} ranges, {base} at the start, {begun} steps of core changes begun and \
             {ended} ended; mean tick and step of data {:?} µs; {} failures",
            started.elapsed(),
            rows - ROWS,
            slowest[0],
            slowest[1],
            slowest[2],
            node.ranges().len(),
            mean_micros(),
            failed.len(),
        );
        assert!(failed.is_empty(), "{report}: first failures {:?}", &failed[..failed.len().min(5)]);
        assert_eq!((cut, calm), (TABLES, PASSES), "not all cut and moved in time: {report}");
        assert!(begun > 0, "no range changed its core: {report}");
        drop(c);
        node.stop();
    }
}
