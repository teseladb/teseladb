//! A node whose replica of a range a configuration change removed lets go of it (007 FR-015 and its replica
//! removal): once Group 0's descriptor no longer names the node and the change settled, the node runs no group of
//! the range, its metrics no longer report it, its data leaves the store (the files go, a compaction collects the
//! rest) and a restart does not bring it back; the nodes that keep the range go on serving it. A node that was down
//! while it was removed does the same once it starts.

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
mod cases {
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    use teseladb_lsm::LsmConfig;
    use teseladb_server::admin_http::{Method, request};
    use teseladb_server::node::NodeConfig;
    use teseladb_server::procs::{NodeArgs, NodeProc, start_self};
    use teseladb_types::NodeId;

    use super::common::{READY, config, local};
    use super::ranges::{self, admin};
    use super::rel_client::Client;

    /// Rows of [`TEXT`] bytes each: about 6 MiB, which the store holds compressed in about 4.5 MiB.
    const ROWS: usize = 3000;
    const TEXT: usize = 2000;
    /// Far less than the rows, so that nearly all of them go to files.
    const MEMTABLE: u64 = 256 << 10;
    /// What a node's store holds once it holds the table, and the most it may hold once it lets go of it.
    const HELD_BYTES: u64 = 3 << 20;
    const LEFT_BYTES: u64 = 1 << 20;
    /// How long a drain and the removal that follows it may take.
    const MOVE: Duration = Duration::from_secs(120);
    const MOVED: &str = "the ranges to leave the drained node";

    /// A node on files in the directory it is given, with an administration port.
    pub fn recipe(a: &NodeArgs) -> NodeConfig {
        NodeConfig {
            data_dir: a.dir.clone(),
            admin_listen: Some(local()),
            lsm: LsmConfig { memtable_bytes: MEMTABLE, ..LsmConfig::default() },
            ..config(a.join.clone())
        }
    }

    fn admin_at(n: &NodeProc) -> String {
        n.admin_addr().expect("an administration port").to_string()
    }

    /// Waits up to [`MOVE`] for `f`; past it the test fails with what `f` last said.
    fn wait(what: &str, mut f: impl FnMut() -> Result<(), String>) {
        let end = Instant::now() + MOVE;
        loop {
            let last = match f() {
                Ok(()) => return,
                Err(e) => e,
            };
            assert!(Instant::now() < end, "timed out waiting for {what}: {last}");
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// Text of `len` characters that a compression does not shrink much.
    fn text(seed: usize, len: usize) -> String {
        const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut x = u64::try_from(seed).unwrap().wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        (0..len)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                char::from(ALPHABET[(x % 64) as usize])
            })
            .collect()
    }

    fn insert(c: &mut Client) {
        c.run("create table t (a int primary key, b text)");
        for first in (0..ROWS).step_by(250) {
            let row = |i: usize| format!("({i}, '{}')", text(i, TEXT));
            let rows: Vec<String> = (first..first + 250).map(row).collect();
            c.run(&format!("insert into t values {}", rows.join(", ")));
        }
    }

    /// The table read through node `n` has all its rows.
    fn full(n: &NodeProc) -> Result<(), String> {
        let rows = Client::of(n).attempt("select count(*), sum(length(b)) from t")?;
        let all = [[ROWS.to_string(), (ROWS * TEXT).to_string()]];
        if rows == all { Ok(()) } else { Err(format!("{rows:?}")) }
    }

    /// The bytes of the files of every core's store under `dir`.
    fn store_bytes(dir: &Path) -> u64 {
        fn walk(p: &Path) -> u64 {
            let Ok(entries) = std::fs::read_dir(p) else { return 0 };
            entries
                .filter_map(Result::ok)
                .map(|e| {
                    let path = e.path();
                    if path.is_dir() { walk(&path) } else { e.metadata().map_or(0, |m| m.len()) }
                })
                .sum()
        }
        std::fs::read_dir(dir)
            .expect("the node's directory")
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().starts_with("core-"))
            .map(|e| walk(&e.path().join("lsm")))
            .sum()
    }

    /// The replicas node `n` runs on its cores, as its administration port lists them.
    fn replicas_on(n: &NodeProc) -> Result<usize, String> {
        Ok(ranges::all(&admin_at(n))?.iter().map(|r| r.replicas_here).sum())
    }

    /// The ranges node `n` reports in its metrics.
    fn ranges_in_metrics(n: &NodeProc) -> Result<Vec<String>, String> {
        let (status, body) =
            request(&admin_at(n), Method::Get, "/metrics", b"").map_err(|e| format!("{e:?}"))?;
        if status != 200 {
            return Err(format!("status {status}"));
        }
        let text = String::from_utf8(body).map_err(|e| e.to_string())?;
        Ok(text
            .lines()
            .filter(|l| l.starts_with("teseladb_range_applied_index{"))
            .map(str::to_owned)
            .collect())
    }

    /// Node `n`, on `dir`, holds no replica: no group, no metric and almost nothing in its store.
    fn holds_nothing(n: &NodeProc, dir: &Path, after: &str) {
        wait(&format!("no replica on the node after {after}"), || {
            let here = replicas_on(n)?;
            let metrics = ranges_in_metrics(n)?;
            (here == 0 && metrics.is_empty())
                .then_some(())
                .ok_or_else(|| format!("{here} replicas, metrics {metrics:?}"))
        });
        wait(&format!("the store emptied after {after}"), || {
            let bytes = store_bytes(dir);
            (bytes < LEFT_BYTES).then_some(()).ok_or_else(|| format!("{bytes} bytes in the store"))
        });
    }

    /// Waits until the voters of every range are these nodes, as `n1` has them.
    fn placed(what: &str, n1: &NodeProc, on: &[NodeId]) {
        let on: BTreeSet<u64> = on.iter().map(|n| n.0).collect();
        wait(what, || {
            let all = ranges::all(&admin_at(n1))?;
            let there = |r: &ranges::Range| r.voters.iter().copied().collect::<BTreeSet<_>>() == on;
            // The first range and that of SQL.
            let done = all.len() > 1 && all.iter().all(there);
            done.then_some(()).ok_or_else(|| format!("{all:?}"))
        });
    }

    /// Three nodes holding the table, each with its data on disk, and a fourth with nothing yet.
    fn cluster(root: &Path) -> (Vec<PathBuf>, Vec<NodeProc>, Vec<String>) {
        let _ = std::fs::remove_dir_all(root);
        let dirs: Vec<PathBuf> = (1..=4).map(|i| root.join(format!("n{i}"))).collect();
        for d in &dirs {
            std::fs::create_dir_all(d).unwrap();
        }
        let n1 = start_self("node", &[], Some(&dirs[0]), &[]);
        assert!(n1.wait_ready(READY));
        let seed = vec![n1.peer_addr().to_string()];
        let n2 = start_self("node", &seed, Some(&dirs[1]), &[]);
        let n3 = start_self("node", &seed, Some(&dirs[2]), &[]);
        assert!(n2.wait_ready(READY) && n3.wait_ready(READY));
        let three = [n1.node_id(), n2.node_id(), n3.node_id()];
        placed("three replicas", &n1, &three);
        insert(&mut Client::of(&n1));
        wait("the table on node 3", || full(&n3));
        wait("the rows in the store of node 3", || {
            let held = store_bytes(&dirs[2]);
            (held >= HELD_BYTES).then_some(()).ok_or_else(|| format!("{held} bytes"))
        });
        let n4 = start_self("node", &seed, Some(&dirs[3]), &[]);
        assert!(n4.wait_ready(READY));
        (dirs, vec![n1, n2, n3, n4], seed)
    }

    fn serves(nodes: &[&NodeProc]) {
        for n in nodes {
            wait("the table served", || full(n));
        }
    }

    fn stop_all(nodes: Vec<NodeProc>, root: &Path) {
        for n in nodes.into_iter().rev() {
            n.stop();
        }
        let _ = std::fs::remove_dir_all(root);
    }

    pub fn a_drained_node_lets_go_of_the_replicas_it_no_longer_holds() {
        let root: PathBuf =
            std::env::temp_dir().join(format!("teseladb-removed-drain-{}", std::process::id()));
        let (dirs, nodes, seed) = cluster(&root);
        let [n1, n2, n3, n4]: [NodeProc; 4] = nodes.try_into().ok().unwrap();
        let (code, _, err) = admin(&admin_at(&n1), &["node", "drain", &n3.node_id().0.to_string()]);
        assert_eq!(code, 0, "{err}");
        placed(MOVED, &n1, &[n1.node_id(), n2.node_id(), n4.node_id()]);
        holds_nothing(&n3, &dirs[2], "the drain");
        serves(&[&n1, &n2, &n4]);

        // A restart brings back nothing.
        assert!(n3.stop().success());
        let n3 = start_self("node", &seed, Some(&dirs[2]), &[]);
        holds_nothing(&n3, &dirs[2], "a restart");
        serves(&[&n1, &n2, &n4]);
        stop_all(vec![n1, n2, n3, n4], &root);
    }

    pub fn a_node_removed_while_it_was_down_lets_go_of_its_replica_when_it_starts() {
        let root: PathBuf =
            std::env::temp_dir().join(format!("teseladb-removed-down-{}", std::process::id()));
        let (dirs, nodes, seed) = cluster(&root);
        let [n1, n2, n3, n4]: [NodeProc; 4] = nodes.try_into().ok().unwrap();
        let gone = n3.node_id();
        assert!(n3.stop().success());
        let (code, _, err) = admin(&admin_at(&n1), &["node", "drain", &gone.0.to_string()]);
        assert_eq!(code, 0, "{err}");
        placed(MOVED, &n1, &[n1.node_id(), n2.node_id(), n4.node_id()]);
        let n3 = start_self("node", &seed, Some(&dirs[2]), &[]);
        holds_nothing(&n3, &dirs[2], "its start");
        serves(&[&n1, &n2, &n4]);
        stop_all(vec![n1, n2, n3, n4], &root);
    }
}

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[
            (
                "a_drained_node_lets_go_of_the_replicas_it_no_longer_holds",
                cases::a_drained_node_lets_go_of_the_replicas_it_no_longer_holds,
            ),
            (
                "a_node_removed_while_it_was_down_lets_go_of_its_replica_when_it_starts",
                cases::a_node_removed_while_it_was_down_lets_go_of_its_replica_when_it_starts,
            ),
        ],
        &[("node", cases::recipe)],
    );
}

/// The tests run on Linux only (D-177): elsewhere the program does nothing.
#[cfg(not(target_os = "linux"))]
fn main() {}
