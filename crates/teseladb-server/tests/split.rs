//! Ranges split by size on a running node and their replicas follow the cluster (007 FR-003,
//! FR-005, FR-007, FR-022): with a small split size, writing some rows splits the range of
//! their table several times while the writes go on; the pieces cover the space of SQL without a
//! gap and every row stays readable through the routing table. Two nodes that join then get
//! replicas of every range, those born from a split as a snapshot (their logs lack the data the
//! split left in the founder's LSM), and losing the founder keeps every row and takes writes.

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
    use std::collections::{BTreeMap, BTreeSet};
    use std::time::{Duration, Instant};

    use teseladb_lsm::LsmConfig;
    use teseladb_router::table::RouteEntry;
    use teseladb_server::node::NodeConfig;
    use teseladb_server::procs::{NodeProc, start_self};
    use teseladb_types::NodeId;

    use crate::common::config;
    use crate::procs;
    use crate::ranges::{cover_sql, relational};
    use crate::rel_client::Client;

    const READY: Duration = Duration::from_secs(60);
    const ASK: Duration = Duration::from_secs(2);
    const ROWS: u32 = 1500;
    /// Split size: a few hundred rows. The catalogs of the databases of a new cluster take more than ten megabytes, which
    /// a smaller one would cut into a hundred ranges before the first session.
    const SPLIT_BYTES: u64 = 512 << 10;
    /// Characters of a row's text, under the size from which a row is compressed.
    const TEXT: usize = 1800;

    pub fn main() {
        procs::main(
            &[(
                "a_range_splits_while_it_takes_writes_and_its_halves_get_replicas",
                a_range_splits_while_it_takes_writes_and_its_halves_get_replicas,
            )],
            &[("node", |a| small(a.join.clone()))],
        );
    }

    fn small(join: Vec<String>) -> NodeConfig {
        NodeConfig {
            snapshot_entries: 32,
            split_bytes: SPLIT_BYTES,
            lsm: LsmConfig {
                memtable_bytes: 256 << 10,
                block_bytes: 4096,
                target_file_bytes: 256 << 10,
                l1_bytes: 1 << 20,
                cache_bytes: 1 << 20,
                ..LsmConfig::default()
            },
            ..config(join)
        }
    }

    fn start(join: Vec<String>) -> NodeProc {
        start_self("node", &join, None, &[])
    }

    fn value(i: u32) -> String {
        format!("{i:05}-{}", "w".repeat(TEXT))
    }

    fn until<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
        let end = Instant::now() + READY;
        loop {
            if let Some(v) = f() {
                return v;
            }
            assert!(Instant::now() < end, "never: {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Writes row `i`, which its range takes once it has a leader.
    fn put(c: &mut Client, i: u32) {
        let text = format!("insert into t values ({i}, '{}') on conflict do nothing", value(i));
        until(&format!("write {i}"), || c.attempt(&text).ok());
    }

    /// Reads row `i`, also while its range elects a leader.
    fn get(c: &mut Client, i: u32) -> Vec<Vec<String>> {
        let text = format!("select b from t where a = {i}");
        until(&format!("read {i}"), || c.attempt(&text).ok())
    }

    fn holds(c: &mut Client, rows: std::ops::Range<u32>) {
        for i in rows {
            assert_eq!(get(c, i), [[value(i)]], "row {i}");
        }
    }

    /// The snapshots whose data the cores of `n` with a range of `ranges` received from another node.
    fn ingested(n: &NodeProc, ranges: &[RouteEntry]) -> u64 {
        let of = |r: &RouteEntry| Some((r.core, n.range_status(r.group, ASK)?.ingested));
        ranges.iter().filter_map(of).collect::<BTreeMap<u16, u64>>().values().sum()
    }

    fn a_range_splits_while_it_takes_writes_and_its_halves_get_replicas() {
        let n1 = start(Vec::new());
        assert!(n1.wait_ready(READY));
        let mut c = Client::of(&n1);
        c.run("create table t (a int primary key, b text)");
        let before: BTreeSet<_> = n1.ranges().iter().map(|r| r.group).collect();
        for i in 0..ROWS {
            put(&mut c, i);
        }
        // A split Group 0 recorded may still be on its way when the writes end: each half's state
        // machine ends up with the bounds Group 0 gives it.
        let ranges = until("splits applied as Group 0 records them", || {
            let ranges = relational(n1.ranges());
            let applied = ranges.iter().all(|r| {
                n1.range_status(r.group, ASK)
                    .is_some_and(|s| s.bounds == (r.start.clone(), r.end.clone()))
            });
            let born = ranges.iter().filter(|r| !before.contains(&r.group)).count();
            (born >= 3 && applied).then_some(ranges)
        });
        assert!(cover_sql(&ranges), "{ranges:?}");
        let born = ranges.iter().filter(|r| !before.contains(&r.group));
        assert!(born.clone().all(|r| r.generation >= 1), "{ranges:?}");
        // D-161: the new half of a split by size moves to the least loaded core too.
        until("halves on other cores", || {
            let cores: BTreeSet<u16> = relational(n1.ranges()).iter().map(|r| r.core).collect();
            (cores.len() > 1).then_some(())
        });
        holds(&mut c, 0..ROWS);

        let seed = vec![n1.peer_addr().to_string()];
        let n2 = start(seed.clone());
        let n3 = start(seed);
        assert!(n2.wait_ready(READY) && n3.wait_ready(READY));
        let three = [NodeId(1), NodeId(2), NodeId(3)];
        // The ranges may still split while the replicas move: wait until the table settles.
        let ranges = until("every range with three voters", || {
            let ranges = relational(n1.ranges());
            let all = ranges.iter().all(|r| {
                r.voters == three
                    && [&n1, &n2, &n3]
                        .iter()
                        .all(|n| n.range_status(r.group, ASK).is_some_and(|s| s.voters == three))
            });
            all.then_some(ranges)
        });
        assert!(cover_sql(&ranges), "{ranges:?}");
        // Ranges born before the two nodes joined reach them as snapshots (those born later get
        // their keys from the parent's cut on every replica).
        for n in [&n2, &n3] {
            let got = ingested(n, &ranges);
            assert!(got >= 2, "{:?}: {got} snapshots", n.node_id());
        }
        for r in &ranges {
            let applied = n1.range_status(r.group, ASK).map_or(0, |s| s.applied);
            for n in [&n2, &n3] {
                until("caught up", || {
                    (n.range_status(r.group, ASK)?.applied >= applied).then_some(())
                });
            }
        }
        drop(c);
        n1.stop();

        let mut c = Client::of(&n2);
        holds(&mut c, 0..ROWS);
        for i in ROWS..ROWS + 50 {
            put(&mut c, i);
        }
        holds(&mut Client::of(&n3), ROWS..ROWS + 50);
        drop(c);
        n2.stop();
        n3.stop();
    }
}
