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
mod cases {
    use std::net::SocketAddr;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    use teseladb_bson::{Document, Value};
    use teseladb_server::admin_http::{Method, request};
    use teseladb_server::node::NodeConfig;
    use teseladb_server::procs::{NodeArgs, NodeProc, start_self};
    use teseladb_types::NodeId;

    use super::common::{Client, READY, config, ok};

    const DB: &str = "removed";
    const COLL: &str = "c";
    /// Documents of [`TEXT`] bytes each: about 6 MiB, which the store holds compressed in about 4.5 MiB.
    const DOCS: i32 = 3000;
    const TEXT: usize = 2000;
    /// What a node's store holds once it holds the collection, and the most it may hold once it lets go of it.
    const HELD_BYTES: u64 = 3 << 20;
    const LEFT_BYTES: u64 = 1 << 20;
    /// How long a drain and the removal that follows it may take.
    const MOVE: Duration = Duration::from_secs(120);
    /// The code of a node that authorizes nothing until its copy of the users and roles catches up.
    const NOT_PRIMARY_OR_SECONDARY: i32 = 13436;

    /// A node on files in the directory it is given, with an administration port.
    pub fn recipe(a: &NodeArgs) -> NodeConfig {
        NodeConfig {
            data_dir: a.dir.clone(),
            admin_listen: Some(SocketAddr::from(([127, 0, 0, 1], 0))),
            ..config(a.join.clone())
        }
    }

    /// Runs `teseladb admin --node <at> <args>`: exit code, standard output and error.
    fn admin(at: &str, args: &[&str]) -> (i32, String, String) {
        let argv: Vec<String> =
            ["admin", "--node", at].iter().chain(args).map(|s| (*s).to_owned()).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = teseladb_server::run(&argv, &mut out, &mut err, &|| true);
        (code, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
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
    fn text(seed: i32, len: usize) -> String {
        const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut x = u64::from(seed.unsigned_abs()).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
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
        for first in (0..DOCS).step_by(250) {
            let docs = (first..first + 250)
                .map(|i| Value::Document(Document::new().with("_id", i).with("t", text(i, TEXT))))
                .collect();
            let r = c.run(
                DB,
                Document::new().with("insert", COLL).with("documents", Value::Array(docs)),
            );
            assert_eq!(r.get("n"), Some(&Value::Int32(250)), "{r:?}");
        }
    }

    /// The documents the collection counts through node `n`.
    fn count(n: &NodeProc) -> Result<i64, String> {
        let r = Client::new(n).run(DB, Document::new().with("count", COLL));
        match r.get("n") {
            Some(Value::Int32(k)) => Ok(i64::from(*k)),
            Some(Value::Int64(k)) => Ok(*k),
            _ => Err(format!("{r:?}")),
        }
    }

    /// `compact` on node `n`: its memtables flushed and its files compacted (007 FR-018).
    fn compact(n: &NodeProc) {
        let r = Client::new(n).run(DB, Document::new().with("compact", COLL).with("force", true));
        assert!(ok(&r), "{r:?}");
    }

    /// `compact` on node `n` if it authorizes commands. A node removed from the cluster while it was down holds no
    /// authorization lease (013 FR-012): its copy of Group 0 stopped before the drain and no longer catches up, so it
    /// refuses every command, `compact` too, with `NotPrimaryOrSecondary` (007 FR-001); its replica's files then go
    /// without one, as a drained node's do.
    fn compact_if_authorized(n: &NodeProc) {
        let r = Client::new(n).run(DB, Document::new().with("compact", COLL).with("force", true));
        let refused = r.get("code") == Some(&Value::Int32(NOT_PRIMARY_OR_SECONDARY));
        assert!(ok(&r) || refused, "{r:?}");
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

    /// The replicas of data ranges node `n` runs on its cores, as its administration port lists them.
    fn replicas_on(n: &NodeProc) -> Result<usize, String> {
        let (code, out, err) = admin(&admin_at(n), &["--format", "json", "ranges"]);
        if code != 0 {
            return Err(err);
        }
        Ok(out.matches("\"awaitingSnapshot\"").count())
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

    /// Node `n`, on `dir`, holds no replica of a data range: no group, no metric and almost nothing
    /// in its store, after a compaction when it `serves_clients`.
    fn holds_nothing(n: &NodeProc, dir: &Path, after: &str, serves_clients: bool) {
        wait(&format!("no replica on the node after {after}"), || {
            let here = replicas_on(n)?;
            let metrics = ranges_in_metrics(n)?;
            (here == 0 && metrics.is_empty())
                .then_some(())
                .ok_or_else(|| format!("{here} replicas, metrics {metrics:?}"))
        });
        wait(&format!("the store emptied after {after}"), || {
            // A drained node closed its clients' port (FR-015): its files go without a `compact`.
            if serves_clients {
                compact_if_authorized(n);
            }
            let bytes = store_bytes(dir);
            (bytes < LEFT_BYTES).then_some(()).ok_or_else(|| format!("{bytes} bytes in the store"))
        });
    }

    /// Waits until Group 0's data range has `kept` among its replicas, not `gone`, and settled.
    fn moved(n1: &NodeProc, kept: &[&NodeProc], gone: NodeId) {
        let kept: Vec<_> = kept.iter().map(|n| n.node_id()).collect();
        wait("the range to leave the drained node", || {
            let d = n1.view(READY).and_then(|v| v.data_range).ok_or("no view")?;
            let nodes = d.nodes();
            let done =
                kept.iter().all(|n| nodes.contains(n)) && !nodes.contains(&gone) && !d.settling;
            done.then_some(()).ok_or_else(|| format!("{d:?}"))
        });
    }

    /// Three nodes holding the collection, each with its data on disk, and a fourth with nothing yet.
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
        wait("three replicas", || {
            let d = n1.view(READY).and_then(|v| v.data_range).ok_or("no view")?;
            (d.nodes() == three && !d.settling).then_some(()).ok_or_else(|| format!("{d:?}"))
        });
        insert(&mut Client::new(&n1));
        wait("the documents on node 3", || match count(&n3)? {
            k if k == i64::from(DOCS) => Ok(()),
            k => Err(format!("{k} documents")),
        });
        compact(&n3);
        let held = store_bytes(&dirs[2]);
        assert!(held >= HELD_BYTES, "node 3 holds the collection: {held} bytes in its store");
        let n4 = start_self("node", &seed, Some(&dirs[3]), &[]);
        assert!(n4.wait_ready(READY));
        (dirs, vec![n1, n2, n3, n4], seed)
    }

    fn serves(nodes: &[&NodeProc]) {
        for n in nodes {
            wait("the collection served", || match count(n)? {
                k if k == i64::from(DOCS) => Ok(()),
                k => Err(format!("{k} documents")),
            });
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
        moved(&n1, &[&n2, &n4], n3.node_id());
        holds_nothing(&n3, &dirs[2], "the drain", false);
        serves(&[&n1, &n2, &n4]);

        // A restart brings back nothing.
        assert!(n3.stop().success());
        let n3 = start_self("node", &seed, Some(&dirs[2]), &[]);
        holds_nothing(&n3, &dirs[2], "a restart", false);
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
        moved(&n1, &[&n2, &n4], gone);
        let n3 = start_self("node", &seed, Some(&dirs[2]), &[]);
        // Its copy of Group 0 stopped before the drain: it still names the node, whose clients'
        // port stays open, though without an authorization lease it refuses the commands.
        holds_nothing(&n3, &dirs[2], "its start", true);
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
