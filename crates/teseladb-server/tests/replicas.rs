//! Nodes that join get replicas of the ranges of SQL (005 FR-016, FR-012): with three nodes the
//! balancer on Group 0's leader asks for three replicas, the range's leader adds the two new nodes
//! as learners and promotes them, and Group 0 records the change as settled. The founder's log is
//! compacted before they join, so each one receives the range by export and ingestion from
//! another replica. Losing the founder then leaves a range that elects a leader, keeps every
//! row and takes writes. The same runs on the engine's files, where the pieces of the exported
//! files go from the disk executor's reads to the joining nodes (012 FR-026, 023 FR-017).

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
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    use teseladb_lsm::LsmConfig;
    use teseladb_raft::Role;
    use teseladb_server::data::DataStatus;
    use teseladb_server::node::NodeConfig;
    use teseladb_server::procs::{NodeProc, start_self};
    use teseladb_types::{GroupId, NodeId};

    use crate::common::{DataDir, READY, config, until};
    use crate::procs;
    use crate::ranges::relational;
    use crate::rel_client::Client;

    const ASK: Duration = Duration::from_secs(2);
    const ROWS: u32 = 400;

    pub fn main() {
        procs::main(
            &[
                (
                    "nodes_that_join_receive_the_range_and_survive_the_loss_of_the_founder",
                    nodes_that_join_receive_the_range_and_survive_the_loss_of_the_founder,
                ),
                (
                    "nodes_on_the_engine_s_files_receive_the_range_from_its_reads",
                    nodes_on_the_engine_s_files_receive_the_range_from_its_reads,
                ),
            ],
            &[("replicas", |a| small(a.join.clone()))],
        );
    }

    /// Snapshots every 32 entries and a memtable of 256 KiB, which the catalog of a new cluster fills several times: the
    /// founder's log is compacted well before the others join.
    fn small(join: Vec<String>) -> NodeConfig {
        NodeConfig {
            snapshot_entries: 32,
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

    fn value(i: u32) -> String {
        format!("{i:05}-{}", "w".repeat(300))
    }

    fn insert(i: u32) -> String {
        format!("insert into t values ({i}, '{}') on conflict do nothing", value(i))
    }

    /// The ranges of SQL that a node knows of.
    fn groups(n: &NodeProc) -> Vec<GroupId> {
        relational(n.ranges()).iter().map(|r| r.group).collect()
    }

    fn status(n: &NodeProc, range: GroupId) -> DataStatus {
        n.range_status(range, ASK).expect("the range's core answers")
    }

    fn nodes_that_join_receive_the_range_and_survive_the_loss_of_the_founder() {
        join_and_lose_the_founder(|join| start_self("replicas", &join, None, &[]));
    }

    fn nodes_on_the_engine_s_files_receive_the_range_from_its_reads() {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let base = DataDir::new("replicas-files");
        // Each node process on the engine's files, in a directory of its own.
        join_and_lose_the_founder(|join| {
            let dir = base.0.join(NEXT.fetch_add(1, Ordering::Relaxed).to_string());
            start_self("replicas", &join, Some(&dir), &[])
        });
    }

    /// The test with each node from `start`, which takes the addresses to join.
    fn join_and_lose_the_founder(start: impl Fn(Vec<String>) -> NodeProc) {
        let n1 = start(Vec::new());
        assert!(n1.wait_ready(READY));
        let mut c = Client::of(&n1);
        c.run("create table t (a int primary key, b text)");
        for i in 0..ROWS {
            c.run(&insert(i));
        }
        let seed = vec![n1.peer_addr().to_string()];
        let n2 = start(seed.clone());
        let n3 = start(seed);
        assert!(n2.wait_ready(READY) && n3.wait_ready(READY));
        let three = [NodeId(1), NodeId(2), NodeId(3)];
        // Group 0 records the change of every range as settled, with three voters.
        let ranges = until("three voters of every range", || {
            let ranges = relational(n1.ranges());
            let settled = |r: &teseladb_router::table::RouteEntry| {
                r.voters == three
                    && [&n1, &n2, &n3].iter().all(|n| {
                        n.range_status(r.group, ASK)
                            .is_some_and(|s| s.voters == three && s.learners.is_empty())
                    })
            };
            (!ranges.is_empty() && ranges.iter().all(settled)).then(|| groups(&n1))
        });
        // Each new replica received the data by export and ingestion.
        for (n, range) in [&n2, &n3].iter().flat_map(|n| ranges.iter().map(move |r| (n, *r))) {
            let s = status(n, range);
            assert!(s.ingested >= 1 && !s.waiting_data, "{:?}: {s:?}", n.node_id());
            let applied = status(&n1, range).applied;
            until("caught up", || (status(n, range).applied >= applied).then_some(()));
        }
        drop(c);
        n1.stop();

        let alive = [&n2, &n3];
        for range in ranges {
            until("a new leader", || {
                alive.iter().any(|n| status(n, range).role == Some(Role::Leader)).then_some(())
            });
        }
        let mut c = Client::of(&n2);
        until("a write", || c.attempt(&insert(ROWS)).ok());
        for n in alive {
            let mut c = Client::of(n);
            let rows = until("the rows", || c.attempt("select a, b from t order by a").ok());
            let expected: Vec<_> = (0..=ROWS).map(|i| vec![i.to_string(), value(i)]).collect();
            assert!(rows == expected, "{} rows on {:?}", rows.len(), n.node_id());
        }
        drop(c);
        n2.stop();
        n3.stop();
    }
}
