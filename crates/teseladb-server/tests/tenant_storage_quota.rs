//! 007 T050 (FR-031, FR-036, SC-009): the storage quota of a tenant on three nodes. Its writes fail
//! with 14031 `OutOfDiskSpace` and the words of the contract once its data reaches
//! `storageBytes`; reads, deletes, `drop` and an `update` that only `$unset`s go on; deleting
//! frees it at the next read of its data; the default tenant is never held; and `maxCollections`,
//! `maxDatabases` and `maxSearchIndexes` refuse what goes past them, also a collection created by
//! writing to it.

#[cfg(target_os = "linux")]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;
#[cfg(target_os = "linux")]
mod secured;

#[cfg(target_os = "linux")]
use std::time::Duration;

#[cfg(target_os = "linux")]
use common::{Client, batch, docs, ok, until};
#[cfg(target_os = "linux")]
use secured::{PASSWORD, ROOT_PASSWORD, admin_out as admin, login, secured as start};
#[cfg(target_os = "linux")]
use teseladb_bson::{Document, Value};
#[cfg(target_os = "linux")]
use teseladb_server::procs::NodeProc;

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[
            (
                "writes_stop_at_the_storage_quota_and_deleting_frees_it",
                writes_stop_at_the_storage_quota_and_deleting_frees_it,
            ),
            (
                "collections_databases_and_search_indexes_stop_at_their_limits",
                collections_databases_and_search_indexes_stop_at_their_limits,
            ),
            (
                "the_objects_of_the_archive_count_in_the_storage_quota",
                the_objects_of_the_archive_count_in_the_storage_quota,
            ),
        ],
        &[("secured", |a| secured::config(a.join.clone())), ("archived", archived_config)],
    );
}

/// The cold tier of the nodes of the test process `test`: one folder for its three node processes.
#[cfg(target_os = "linux")]
fn archive_dir(test: u32) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("teseladb-quota-archive-{test}"))
}

/// The recipe `archived`: `secured` with a cold tier on the folder of the test that started the node, a pass every
/// 100 ms (025 FR-060).
#[cfg(target_os = "linux")]
fn archived_config(a: &teseladb_server::procs::NodeArgs) -> teseladb_server::node::NodeConfig {
    let mut cfg = secured::config(a.join.clone());
    if let Some(c) = cfg.client.as_mut() {
        let dir = archive_dir(std::os::unix::process::parent_id());
        c.archive = Some(teseladb_server::archive_job::ArchiveConfig {
            url: format!("file://{}", dir.display()),
            every: Duration::from_millis(100),
            ..teseladb_server::archive_job::ArchiveConfig::default()
        });
    }
    cfg
}

/// A node process of the recipe `archived`, ready.
#[cfg(target_os = "linux")]
fn start_archived(join: Vec<String>) -> NodeProc {
    let node = teseladb_server::procs::start_self("archived", &join, None, &[]);
    assert!(node.wait_ready(common::READY));
    node
}

#[cfg(target_os = "linux")]
const OUT_OF_DISK_SPACE: i32 = 14031;

#[cfg(target_os = "linux")]
fn code(r: &Document) -> Option<i32> {
    match r.get("code") {
        Some(Value::Int32(c)) => Some(*c),
        _ => None,
    }
}

/// Whether `r` carries the `RetryableError` label.
#[cfg(target_os = "linux")]
fn retryable(r: &Document) -> bool {
    matches!(r.get("errorLabels"), Some(Value::Array(labels))
        if labels.iter().any(|l| l == &Value::from("RetryableError")))
}

#[cfg(target_os = "linux")]
fn errmsg(r: &Document) -> String {
    match r.get("errmsg") {
        Some(Value::String(s)) => s.clone(),
        _ => String::new(),
    }
}

#[cfg(target_os = "linux")]
fn cluster() -> (Vec<NodeProc>, Client) {
    cluster_of(start)
}

/// Three nodes started with `start`, the tenant `acme` and its user Ann.
#[cfg(target_os = "linux")]
fn cluster_of(start: fn(Vec<String>) -> NodeProc) -> (Vec<NodeProc>, Client) {
    let first = start(Vec::new());
    let seed = vec![first.peer_addr().to_string()];
    let mut nodes = vec![first];
    nodes.extend((0..2).map(|_| start(seed.clone())));
    admin(&nodes[0], &["tenant", "create", "acme"]);
    let mut root = Client::new(&nodes[0]);
    assert!(ok(&login(&mut root, "root", ROOT_PASSWORD)));
    let create = Document::new()
        .with("createUser", "ann")
        .with("pwd", PASSWORD)
        .with(
            "roles",
            Value::Array(vec![
                Value::from("readWriteAnyDatabase"),
                Value::from("dbAdminAnyDatabase"),
            ]),
        )
        .with("mechanisms", Value::Array(vec![Value::from("SCRAM-SHA-256")]))
        .with("$tenant", "acme");
    assert!(ok(&root.run("admin", create)));
    (nodes, root)
}

#[cfg(target_os = "linux")]
fn ann(node: &NodeProc) -> Client {
    until("Ann signs in", || {
        let mut c = Client::new(node);
        ok(&login(&mut c, "ann", PASSWORD)).then_some(c)
    })
}

#[cfg(target_os = "linux")]
fn big(from: i32, n: i32) -> Document {
    let docs: Vec<Value> = (from..from + n)
        .map(|i| Value::Document(Document::new().with("_id", i).with("f", "x".repeat(4_000))))
        .collect();
    Document::new().with("insert", "c").with("documents", Value::Array(docs))
}

#[cfg(target_os = "linux")]
fn stop(nodes: Vec<NodeProc>) {
    for n in nodes.into_iter().rev() {
        n.stop();
    }
}

#[cfg(target_os = "linux")]
fn writes_stop_at_the_storage_quota_and_deleting_frees_it() {
    let (nodes, mut root) = cluster();
    let mut c = ann(&nodes[1]);
    assert!(ok(&c.run("app", big(0, 5))));
    // A limit below what it uses holds every write that makes it grow, at the next read of it.
    admin(&nodes[0], &["tenant", "limits", "acme", "--storage-bytes", "1000"]);
    let refused = until("the quota", || {
        let r = c.run("app", big(100, 1));
        let first = match r.get("writeErrors") {
            Some(Value::Array(e)) => match &e[0] {
                Value::Document(d) => Some(d.clone()),
                _ => None,
            },
            _ if !ok(&r) => Some(r),
            _ => None,
        };
        first
            .filter(|e| errmsg(e).ends_with(" of 1000 bytes") && errmsg(e).contains(": 2"))
            .or_else(|| {
                std::thread::sleep(Duration::from_millis(200));
                None
            })
    });
    assert_eq!(code(&refused), Some(OUT_OF_DISK_SPACE), "{refused:?}");
    assert!(errmsg(&refused).starts_with("tenant acme is over its storage quota: "), "{refused:?}");
    // Reads go on, an update that only `$unset`s too, and one that sets does not.
    let r = c.run("app", Document::new().with("find", "c").with("batchSize", 1));
    assert_eq!(batch(&r, "firstBatch").len(), 1, "{r:?}");
    let unset = Document::new()
        .with("q", Document::new())
        .with("u", Document::new().with("$unset", Document::new().with("f", 1)))
        .with("multi", true);
    assert!(ok(&c.run(
        "app",
        Document::new()
            .with("update", "c")
            .with("updates", Value::Array(vec![Value::Document(unset)]))
    )));
    let set = Document::new()
        .with("q", Document::new())
        .with("u", Document::new().with("$set", Document::new().with("g", 1)));
    let r = c.run(
        "app",
        Document::new()
            .with("update", "c")
            .with("updates", Value::Array(vec![Value::Document(set)])),
    );
    assert_eq!(code(&r), Some(OUT_OF_DISK_SPACE), "{r:?}");
    // The default tenant is never held.
    assert!(ok(
        &root.run("app", Document::new().with("insert", "root").with("documents", docs(0..3)))
    ));
    // Dropping frees the data, and writes come back at the next read of it on every node.
    assert!(ok(&c.run("app", Document::new().with("drop", "c"))));
    for (i, node) in (0_i32..).zip(&nodes) {
        let mut w = ann(node);
        until("the freed quota", || {
            let r =
                w.run("app", Document::new().with("insert", "d").with("documents", docs(i..i + 1)));
            (ok(&r) && r.get("writeErrors").is_none()).then_some(())
        });
    }
    stop(nodes);
}

/// The value of `field` in the output of `tenant usage`.
#[cfg(target_os = "linux")]
fn usage(node: &NodeProc, field: &str) -> u64 {
    let out = admin(node, &["tenant", "usage", "acme"]);
    out.lines()
        .find_map(|l| l.strip_prefix(&format!("{field}\t")))
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0)
}

/// 025 T148 (FR-068, FR-079): the objects the archive job writes for a tenant's collection count in its
/// `storageBytes` with its local data, so a quota above the local data but below both holds its writes.
#[cfg(target_os = "linux")]
fn the_objects_of_the_archive_count_in_the_storage_quota() {
    const JAN_2020_MS: i64 = 1_577_836_800_000;
    let dir = archive_dir(std::process::id());
    drop(std::fs::remove_dir_all(&dir));
    std::fs::create_dir_all(&dir).expect("the cold tier's folder");
    let (nodes, _root) = cluster_of(start_archived);
    let mut c = ann(&nodes[1]);
    let dated: Vec<Value> = (0..5)
        .map(|i| {
            Value::Document(
                Document::new()
                    .with("_id", i)
                    .with("t", Value::DateTime(JAN_2020_MS + i64::from(i) * 86_400_000))
                    .with("f", "x".repeat(4_000)),
            )
        })
        .collect();
    assert!(ok(
        &c.run("app", Document::new().with("insert", "ev").with("documents", Value::Array(dated)))
    ));
    let local = until("the local data in the usage", || {
        let n = usage(&nodes[0], "storageBytes");
        (n > 0).then_some(n)
    });
    // The tenant's switch of the cold tier is off by default (FR-061, FR-079).
    admin(&nodes[0], &["tenant", "limits", "acme", "--archive", "on"]);
    // A copy without release: the documents stay local and their objects are written too.
    let rule =
        Document::new().with("field", "t").with("afterSeconds", 0_i64).with("release", false);
    let mut last = Document::new();
    let set = (0..600).any(|_| {
        last = c.run("app", Document::new().with("collMod", "ev").with("archive", rule.clone()));
        ok(&last) || {
            std::thread::sleep(Duration::from_millis(50));
            false
        }
    });
    assert!(set, "the rule was refused for 30 s: {last:?}");
    let archived = until("the archive of the five documents", || {
        let r = c.run("app", Document::new().with("collStats", "ev"));
        let Some(Value::Document(a)) = r.get("archive") else { return None };
        let n = |name: &str| match a.get(name) {
            Some(Value::Int64(n)) => *n,
            Some(Value::Int32(n)) => i64::from(*n),
            _ => 0,
        };
        (n("rows") == 5).then(|| u64::try_from(n("bytes")).unwrap_or(0))
    });
    assert!(archived > 0, "the objects have bytes");
    let total = until("the objects in the usage", || {
        let n = usage(&nodes[0], "storageBytes");
        (n >= local + archived).then_some(n)
    });
    // Above the local data, below the local data and the objects: the writes stop.
    let quota = (total - archived / 2).to_string();
    admin(&nodes[0], &["tenant", "limits", "acme", "--storage-bytes", &quota]);
    let refused = until("the quota with the objects", || {
        let r = c.run("app", big(100, 1));
        let first = match r.get("writeErrors") {
            Some(Value::Array(e)) => match &e[0] {
                Value::Document(d) => Some(d.clone()),
                _ => None,
            },
            // A retryable error (the node has not read the tenant's new limits yet) is tried again.
            _ if !ok(&r) && !retryable(&r) => Some(r),
            _ => None,
        };
        first.or_else(|| {
            std::thread::sleep(Duration::from_millis(200));
            None
        })
    });
    assert_eq!(code(&refused), Some(OUT_OF_DISK_SPACE), "{refused:?}");
    stop(nodes);
    drop(std::fs::remove_dir_all(&dir));
}

#[cfg(target_os = "linux")]
fn collections_databases_and_search_indexes_stop_at_their_limits() {
    let (nodes, _root) = cluster();
    admin(
        &nodes[0],
        &[
            "tenant",
            "limits",
            "acme",
            "--max-collections",
            "2",
            "--max-databases",
            "1",
            "--max-search-indexes",
            "1",
        ],
    );
    let mut c = ann(&nodes[2]);
    // Before the limits reach this node the third collection is created; it goes again, or creating it once more,
    // which a collection that exists answers with ok, would never be refused.
    let r = until("the limits on the node", || {
        assert!(ok(&c.run("app", Document::new().with("create", "a"))));
        assert!(ok(&c.run("app", Document::new().with("create", "b"))));
        let r = c.run("app", Document::new().with("create", "x"));
        if ok(&r) {
            assert!(ok(&c.run("app", Document::new().with("drop", "x"))));
            return None;
        }
        Some(r)
    });
    assert_eq!(code(&r), Some(OUT_OF_DISK_SPACE), "{r:?}");
    assert_eq!(errmsg(&r), "tenant acme is over its collection quota: 2 of 2");
    // Writing to a new collection creates it, and is refused the same.
    let r = c.run("app", Document::new().with("insert", "implicit").with("documents", docs(0..1)));
    let text = format!("{r:?}");
    assert!(text.contains("14031") && text.contains("collection quota"), "{r:?}");
    // Another database, past `maxDatabases`.
    assert!(ok(&c.run("app", Document::new().with("drop", "b"))));
    let r = c.run("other", Document::new().with("create", "c"));
    assert_eq!(errmsg(&r), "tenant acme is over its database quota: 1 of 1", "{r:?}");
    // A second search index.
    let index = |name: &str| {
        Value::Document(Document::new().with("name", name).with(
            "definition",
            Document::new().with("mappings", Document::new().with("dynamic", true)),
        ))
    };
    let create = |name: &str| {
        Document::new()
            .with("createSearchIndexes", "a")
            .with("indexes", Value::Array(vec![index(name)]))
    };
    let r = c.run("app", create("one"));
    assert!(ok(&r), "{r:?}");
    let r = c.run("app", create("two"));
    assert_eq!(code(&r), Some(OUT_OF_DISK_SPACE), "{r:?}");
    assert_eq!(errmsg(&r), "tenant acme is over its search index quota: 1 of 1");
    stop(nodes);
}

/// The tests run on Linux only (D-177): elsewhere the program does nothing.
#[cfg(not(target_os = "linux"))]
fn main() {}
