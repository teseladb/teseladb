//! 025 T149 (FR-061, FR-065): the archive job of a node with `--archive-url` on a `file://`
//! store. A copy writes the documents whose rule field is a date below the cut into files of the
//! store, read back and checked, and proposes their entries; documents without the field or with
//! a field that is no date stay local and out of the files. With `release` the job proposes
//! `Freeze` first: from then on a write of a document dated below the cut is refused with
//! `IllegalOperation` (20), and the job releases the windows it wrote.

#[cfg(target_os = "linux")]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;

#[cfg(target_os = "linux")]
use std::time::Duration;

#[cfg(target_os = "linux")]
use common::{Client, READY, batch, config, ok, until};
#[cfg(target_os = "linux")]
use teseladb_bson::{Document, Value};
#[cfg(target_os = "linux")]
use teseladb_io::engine::disk::DiskPlace;
#[cfg(target_os = "linux")]
use teseladb_server::archive_job::ArchiveConfig;
#[cfg(target_os = "linux")]
use teseladb_server::node::{Node, NodeConfig};

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[
            (
                "a_copy_writes_the_dated_documents_and_leaves_the_others_local",
                a_copy_writes_the_dated_documents_and_leaves_the_others_local,
            ),
            (
                "a_release_freezes_the_writes_below_the_cut_and_releases_what_it_wrote",
                a_release_freezes_the_writes_below_the_cut_and_releases_what_it_wrote,
            ),
            (
                "the_reads_of_a_released_window_take_its_files",
                the_reads_of_a_released_window_take_its_files,
            ),
            (
                "a_released_time_series_freezes_and_hides_its_buckets_by_their_last_measurement",
                a_released_time_series_freezes_and_hides_its_buckets_by_their_last_measurement,
            ),
            (
                "a_release_archives_and_releases_the_documents_of_every_partition",
                a_release_archives_and_releases_the_documents_of_every_partition,
            ),
            ("a_write_does_not_see_a_released_document", a_write_does_not_see_a_released_document),
            (
                "an_index_plan_over_a_released_window_takes_the_entries_of_its_files",
                an_index_plan_over_a_released_window_takes_the_entries_of_its_files,
            ),
            (
                "a_purge_deletes_the_objects_of_a_copy_and_is_refused_once_entries_were_released",
                a_purge_deletes_the_objects_of_a_copy_and_is_refused_once_entries_were_released,
            ),
            (
                "dropping_a_collection_deletes_its_objects_once_the_store_answers",
                dropping_a_collection_deletes_its_objects_once_the_store_answers,
            ),
            (
                "a_restored_cluster_reads_the_original_objects_and_never_deletes_them",
                a_restored_cluster_reads_the_original_objects_and_never_deletes_them,
            ),
            (
                "the_metrics_give_each_collection_s_archive_and_what_it_released",
                the_metrics_give_each_collection_s_archive_and_what_it_released,
            ),
            (
                "a_dropped_collections_objects_wait_for_the_backup_retention",
                a_dropped_collections_objects_wait_for_the_backup_retention,
            ),
            (
                "nodes_with_different_master_keys_read_each_others_encrypted_objects",
                nodes_with_different_master_keys_read_each_others_encrypted_objects,
            ),
            (
                "a_node_without_any_archived_collection_never_asks_group0_for_the_keys",
                a_node_without_any_archived_collection_never_asks_group0_for_the_keys,
            ),
        ],
        &[("keys", keys_config)],
    );
}

/// The PKI master key the nodes of [`keys_config`] share, from which each derives the ring of
/// the archive keys' shared form (`archive_keys::shared_ring`).
#[cfg(target_os = "linux")]
const CLUSTER_MASTER: [u8; 32] = [9; 32];

/// A node process of a cluster whose archive objects are encrypted: its own master key is
/// `[master; 32]` (`--param master=<n>`: every node a different one, as with KMIP or key files
/// of their own), the cluster's PKI master key is [`CLUSTER_MASTER`], and the cold tier is the
/// folder `--param store=<path>`, with a pass every 100 ms. The transport between the processes
/// stays without TLS: what the archive needs of the PKI is its master key, which the recipe
/// hands over as `secure` would (`lib.rs::encrypt`).
#[cfg(target_os = "linux")]
fn keys_config(a: &teseladb_server::procs::NodeArgs) -> NodeConfig {
    use teseladb_crypto::at_rest::CipherMode;
    let store = a.param("store").expect("store=");
    // `master=none`: a node without encryption at rest, which still seals and reads with the
    // cluster's keys (decisions (5) and (a) of 30-11-2026).
    let master: Option<u8> = match a.param("master").expect("master=") {
        "none" => None,
        n => Some(n.parse().expect("master=<n>")),
    };
    let mut cfg = config(a.join.clone());
    if let Some(c) = cfg.client.as_mut() {
        c.archive = Some(ArchiveConfig {
            url: format!("file://{store}"),
            every: Duration::from_millis(100),
            encryption: master.map(|m| teseladb_server::at_rest::ring(&[m; 32], CipherMode::Gcm)),
            shared: Some(teseladb_server::archive_keys::shared_ring(
                &CLUSTER_MASTER,
                CipherMode::Gcm,
            )),
            ..ArchiveConfig::default()
        });
    }
    cfg
}

/// The archive key id the header of each object of `store` names (025 FR-066); each object has
/// to be sealed.
#[cfg(target_os = "linux")]
fn key_ids(store: &std::path::Path) -> Vec<u16> {
    objects(store)
        .iter()
        .map(|o| {
            let b = std::fs::read(o).unwrap();
            assert_eq!(&b[..4], b"TSA1", "{o:?} is sealed");
            let sealed = teseladb_sql::archive::job::SEALED_OBJECT_SUFFIX;
            assert!(o.to_str().is_some_and(|n| n.ends_with(sealed)), "{o:?} is named sealed");
            u16::from_le_bytes([b[6], b[7]])
        })
        .collect()
}

/// Decision of 30-11-2026: three node processes, each with a master key of its own, share the
/// cluster's archive key through Group 0. The objects one node seals are read by the others; a
/// node that joins later (a rebuilt node) reads them once its job took the key; after
/// `archiveRotateKey` new objects use the new key and the old ones still read on every node.
#[cfg(target_os = "linux")]
fn nodes_with_different_master_keys_read_each_others_encrypted_objects() {
    use teseladb_server::procs::start_self;
    let store = std::env::temp_dir().join(format!("teseladb-archive-keys-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&store);
    std::fs::create_dir_all(&store).unwrap();
    let at = format!("store={}", store.display());
    let n1 = start_self("keys", &[], None, &[&at, "master=1"]);
    assert!(n1.wait_ready(READY));
    let seeds = vec![n1.peer_addr().to_string()];
    let n2 = start_self("keys", &seeds, None, &[&at, "master=2"]);
    assert!(n2.wait_ready(READY));
    // A node without encryption at rest: whatever windows it archives are sealed all the same
    // (every object below names a key), and it reads the others'.
    let n0 = start_self("keys", &seeds, None, &[&at, "master=none"]);
    assert!(n0.wait_ready(READY));
    let mut c1 = Client::new(&n1);
    seed(&mut c1, "events");
    rule(&mut c1, "events", true);
    archived(&mut c1, "events", 5);
    released(&mut c1, "events");
    let ids = key_ids(&store);
    assert!(!ids.is_empty() && ids.iter().all(|id| *id == 1), "{ids:?}");
    // Each node reads them once its job took the key (a pass every 100 ms): a key not taken yet
    // answers 6.
    for node in [&n1, &n2, &n0] {
        let mut c = Client::new(node);
        until("a node reads the other's encrypted objects", || {
            let filter = Document::new().with("_id", 2);
            let all = c.run("app", Document::new().with("find", "events"));
            let one = c.run("app", Document::new().with("find", "events").with("filter", filter));
            let read = ok(&all) && ok(&one);
            (read && batch(&all, "firstBatch").len() == 7 && batch(&one, "firstBatch").len() == 1)
                .then_some(())
        });
    }

    // A node that joins afterwards with another master key (as a rebuilt node does).
    let n3 = start_self("keys", &seeds, None, &[&at, "master=3"]);
    assert!(n3.wait_ready(READY));
    let mut c3 = Client::new(&n3);
    until("the joined node reads the encrypted objects", || {
        let r = c3.run("app", Document::new().with("find", "events"));
        (ok(&r) && batch(&r, "firstBatch").len() == 7).then_some(())
    });

    // A rotation: the objects archived from now on name key 2; the old ones still read.
    let r = c1.run("admin", Document::new().with("archiveRotateKey", 1_i32));
    assert!(ok(&r), "{r:?}");
    assert_eq!(r.get("keyId"), Some(&Value::Int32(2)), "{r:?}");
    seed(&mut c1, "later");
    rule(&mut c1, "later", true);
    archived(&mut c1, "later", 5);
    released(&mut c1, "later");
    let ids = key_ids(&store);
    assert!(ids.contains(&1) && ids.contains(&2), "{ids:?}");
    until("every node reads both collections", || {
        let all = [&n1, &n2, &n3, &n0].iter().all(|n| {
            let mut c = Client::new(*n);
            let a = c.run("app", Document::new().with("find", "events"));
            let b = c.run("app", Document::new().with("find", "later"));
            ok(&a)
                && ok(&b)
                && batch(&a, "firstBatch").len() == 7
                && batch(&b, "firstBatch").len() == 7
        });
        all.then_some(())
    });
    drop(n0);
    drop(n3);
    drop(n2);
    n1.stop();
    let _ = std::fs::remove_dir_all(&store);
}

/// 2020-01-01T00:00:00Z.
#[cfg(target_os = "linux")]
const JAN_2020: i64 = 1_577_836_800_000;
#[cfg(target_os = "linux")]
const DAY: i64 = 86_400_000;

/// A node whose cold tier is a new folder, with a pass every 100 ms.
#[cfg(target_os = "linux")]
fn node(name: &str) -> (Node, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("teseladb-archive-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let node = node_on(&dir, false);
    (node, dir)
}

/// A node whose cold tier is the folder `dir`, with a pass every 100 ms and, with `admin`, its
/// administration port.
#[cfg(target_os = "linux")]
fn node_on(dir: &std::path::Path, admin: bool) -> Node {
    node_with(dir, admin, config(Vec::new()))
}

/// [`node_on`] from `cfg`.
#[cfg(target_os = "linux")]
fn node_with(dir: &std::path::Path, admin: bool, mut cfg: NodeConfig) -> Node {
    if admin {
        cfg.admin_listen = Some(std::net::SocketAddr::from(([127, 0, 0, 1], 0)));
    }
    if let Some(c) = cfg.client.as_mut() {
        c.archive = Some(ArchiveConfig {
            url: format!("file://{}", dir.display()),
            every: Duration::from_millis(100),
            ..ArchiveConfig::default()
        });
    }
    let node = Node::start(cfg, DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(READY));
    node
}

/// Drops what the reads of this process kept of the store in `dir`, and only of it: the tests that run beside this
/// one, each with a store of its own, keep theirs.
#[cfg(target_os = "linux")]
fn forget(dir: &std::path::Path) {
    teseladb_server::archive_reads::forget_store(&format!("file://{}", dir.display()));
}

/// Five documents dated in January 2020, one without the field and one whose field is text.
#[cfg(target_os = "linux")]
fn seed(c: &mut Client, coll: &str) {
    let mut docs: Vec<Value> = (0..5)
        .map(|i| {
            Value::Document(
                Document::new()
                    .with("_id", i)
                    .with("t", Value::DateTime(JAN_2020 + i64::from(i) * DAY)),
            )
        })
        .collect();
    docs.push(Value::Document(Document::new().with("_id", 5)));
    docs.push(Value::Document(Document::new().with("_id", 6).with("t", "2020-01-01")));
    let r =
        c.run("app", Document::new().with("insert", coll).with("documents", Value::Array(docs)));
    assert!(ok(&r), "{r:?}");
}

#[cfg(target_os = "linux")]
fn rule(c: &mut Client, coll: &str, release: bool) {
    let archive =
        Document::new().with("field", "t").with("afterSeconds", 0_i64).with("release", release);
    // Every node has to say it has `--archive-url` first.
    until("the rule", || {
        let r =
            c.run("app", Document::new().with("collMod", coll).with("archive", archive.clone()));
        ok(&r).then_some(())
    });
}

/// `collStats.archive` of `coll`.
#[cfg(target_os = "linux")]
fn archive_stats(c: &mut Client, coll: &str) -> Document {
    let r = c.run("app", Document::new().with("collStats", coll));
    match r.get("archive") {
        Some(Value::Document(d)) => d.clone(),
        _ => Document::new(),
    }
}

#[cfg(target_os = "linux")]
fn count(d: &Document, name: &str) -> i64 {
    match d.get(name) {
        Some(Value::Int64(n)) => *n,
        Some(Value::Int32(n)) => i64::from(*n),
        _ => 0,
    }
}

/// The objects of the store's folder.
#[cfg(target_os = "linux")]
fn objects(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(d) = dirs.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                if p.file_name().is_some_and(|n| n != ".uploads") {
                    dirs.push(p);
                }
            } else if p.to_str().is_some_and(teseladb_sql::archive::job::is_object) {
                found.push(p);
            }
        }
    }
    found
}

/// `collStats.archive` once the archive of `coll` holds `rows` rows; past [`READY`] the test
/// fails with what the job's figures say.
#[cfg(target_os = "linux")]
fn archived(c: &mut Client, coll: &str, rows: i64) -> Document {
    let end = std::time::Instant::now() + READY;
    loop {
        let s = archive_stats(c, coll);
        if count(&s, "rows") == rows {
            return s;
        }
        let job = teseladb_server::archive_metrics::document();
        assert!(std::time::Instant::now() < end, "no archive of {rows} rows: {s:?}, job {job:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// 025 FR-083, FR-084: a node with `--archive-url` and the cluster's rings runs a pass every 100
/// ms, but while no collection has an archive its passes ask Group 0 for nothing; the first rule
/// makes the next pass take the keys.
#[cfg(target_os = "linux")]
fn a_node_without_any_archived_collection_never_asks_group0_for_the_keys() {
    use teseladb_crypto::at_rest::CipherMode;
    let dir = std::env::temp_dir().join(format!("teseladb-archive-idle-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut cfg: NodeConfig = config(Vec::new());
    if let Some(c) = cfg.client.as_mut() {
        c.archive = Some(ArchiveConfig {
            url: format!("file://{}", dir.display()),
            every: Duration::from_millis(100),
            shared: Some(teseladb_server::archive_keys::shared_ring(
                &CLUSTER_MASTER,
                CipherMode::Gcm,
            )),
            ..ArchiveConfig::default()
        });
    }
    let node = Node::start(cfg, DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(READY));
    let mut c = Client::new(&node);
    seed(&mut c, "events");
    // Ten passes and more, over a collection without a rule.
    std::thread::sleep(Duration::from_millis(1_500));
    assert_eq!(teseladb_server::archive_keys::refreshes(), 0, "no pass asked for the keys");
    rule(&mut c, "events", false);
    until("a pass that takes the keys", || {
        (teseladb_server::archive_keys::refreshes() > 0).then_some(())
    });
    drop(node);
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(target_os = "linux")]
fn a_copy_writes_the_dated_documents_and_leaves_the_others_local() {
    let (node, dir) = node("copy");
    let mut c = Client::new(&node);
    seed(&mut c, "events");
    rule(&mut c, "events", false);
    let stats = archived(&mut c, "events", 5);
    assert!(count(&stats, "files") >= 1, "{stats:?}");
    let files = objects(&dir);
    assert_eq!(files.len() as i64, count(&stats, "files"), "{files:?}");
    let bytes: u64 = files.iter().map(|f| std::fs::metadata(f).unwrap().len()).sum();
    assert_eq!(bytes as i64, count(&stats, "bytes"));
    assert!(bytes <= 256 << 20);
    // A copy hides nothing: every document is still read from local.
    let r = c.run("app", Document::new().with("find", "events"));
    assert_eq!(batch(&r, "firstBatch").len(), 7, "{r:?}");
    // A later pass finds nothing more to copy.
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(count(&archive_stats(&mut c, "events"), "rows"), 5);
    drop(node);
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(target_os = "linux")]
fn write_error_code(r: &Document) -> Option<Value> {
    let Some(Value::Array(errors)) = r.get("writeErrors") else { return None };
    match errors.first() {
        Some(Value::Document(d)) => d.get("code").cloned(),
        _ => None,
    }
}

#[cfg(target_os = "linux")]
fn a_release_freezes_the_writes_below_the_cut_and_releases_what_it_wrote() {
    let (node, dir) = node("release");
    let mut c = Client::new(&node);
    seed(&mut c, "events");
    rule(&mut c, "events", true);
    archived(&mut c, "events", 5);
    assert!(!objects(&dir).is_empty());
    // Below the cut: refused, as a new document and as a change of an old one.
    let old = Document::new().with("_id", 50).with("t", Value::DateTime(JAN_2020));
    let r = c.run(
        "app",
        Document::new().with("insert", "events").with("documents", vec![Value::Document(old)]),
    );
    assert_eq!(write_error_code(&r), Some(Value::Int32(20)), "{r:?}");
    // One unordered insert of two documents below the cut counts in the series of refused writes as a single write
    // does (`teseladb_archive_frozen_writes_total`, FR-086). The collection has one partition, so the insert is one
    // write of its range (a write per partition goes through `write_all`, which counts each refused part): it
    // counts once.
    let counted = teseladb_server::archive_metrics::frozen_writes_total();
    let olds: Vec<Value> = [53, 54]
        .into_iter()
        .map(|id| {
            Value::Document(Document::new().with("_id", id).with("t", Value::DateTime(JAN_2020)))
        })
        .collect();
    let r = c.run(
        "app",
        Document::new().with("insert", "events").with("documents", olds).with("ordered", false),
    );
    assert_eq!(write_error_code(&r), Some(Value::Int32(20)), "{r:?}");
    assert!(
        teseladb_server::archive_metrics::frozen_writes_total() > counted,
        "the refused parts of a batch were not counted"
    );
    // Above the cut, and without the field: written as usual.
    let now = Document::new().with("_id", 51).with("t", Value::DateTime(i64::MAX / 2));
    let none = Document::new().with("_id", 52);
    let docs = vec![Value::Document(now), Value::Document(none)];
    let r = c.run("app", Document::new().with("insert", "events").with("documents", docs));
    assert!(ok(&r) && write_error_code(&r).is_none(), "{r:?}");
    drop(node);
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(target_os = "linux")]
fn code(r: &Document) -> Option<Value> {
    r.get("code").cloned()
}

/// The number of documents `cmd` (a `find` or an `aggregate`) gives.
#[cfg(target_os = "linux")]
fn found(c: &mut Client, cmd: Document) -> usize {
    let r = c.run("app", cmd);
    assert!(ok(&r), "{r:?}");
    batch(&r, "firstBatch").len()
}

/// 025 T157: once the range released the window, its documents are read from the files, which
/// a missing store shows: the reads that need a file fail with `HostUnreachable` (6), a read by
/// `_id` of a document still local does not; with the store back, every read kind sees all.
#[cfg(target_os = "linux")]
fn the_reads_of_a_released_window_take_its_files() {
    let (node, dir) = node("reads");
    let mut c = Client::new(&node);
    seed(&mut c, "events");
    rule(&mut c, "events", true);
    archived(&mut c, "events", 5);
    let r = released(&mut c, "events");
    assert_eq!(count(&r, "n"), 0, "{r:?}");
    let away = dir.with_extension("away");
    std::fs::rename(&dir, &away).unwrap();
    // `collStats` above already read the files: the node kept their rows.
    forget(&dir);
    let r = c.run("app", Document::new().with("find", "events"));
    assert_eq!(code(&r), Some(Value::Int32(6)), "{r:?}");
    let by_id = Document::new().with("_id", 2);
    let r = c.run("app", Document::new().with("find", "events").with("filter", by_id.clone()));
    assert_eq!(code(&r), Some(Value::Int32(6)), "{r:?}");
    let local = Document::new().with("_id", 5);
    let filter = Document::new().with("find", "events").with("filter", local);
    assert_eq!(found(&mut c, filter), 1);
    std::fs::rename(&away, &dir).unwrap();

    assert_eq!(found(&mut c, Document::new().with("find", "events")), 7);
    let filter = Document::new().with("find", "events").with("filter", by_id);
    assert_eq!(found(&mut c, filter), 1);
    let sorted = Document::new()
        .with("find", "events")
        .with("sort", Document::new().with("_id", -1))
        .with("limit", 3_i32);
    assert_eq!(found(&mut c, sorted), 3);
    let r = c.run("app", Document::new().with("count", "events"));
    assert_eq!(r.get("n"), Some(&Value::Int32(7)), "{r:?}");
    let r = c.run("app", Document::new().with("distinct", "events").with("key", "_id"));
    assert!(matches!(r.get("values"), Some(Value::Array(v)) if v.len() == 7), "{r:?}");
    let group = Document::new().with(
        "$group",
        Document::new().with("_id", Value::Null).with("n", Document::new().with("$sum", 1_i32)),
    );
    let agg = Document::new()
        .with("aggregate", "events")
        .with("pipeline", vec![Value::Document(group)])
        .with("cursor", Document::new());
    let r = c.run("app", agg);
    let first = batch(&r, "firstBatch");
    assert!(
        matches!(first.first(), Some(Value::Document(d)) if d.get("n") == Some(&Value::Int32(7))),
        "{r:?}"
    );

    // Decision of 30-11-2026: with the store answering, an object the manifest names and the
    // store does not have is lost, not unreachable: `DataCorruptionDetected` (347), which drivers
    // do not retry. The store's folder moved away above was the store not answering (6).
    for object in objects(&dir) {
        std::fs::remove_file(&object).unwrap();
    }
    forget(&dir);
    let r = c.run("app", Document::new().with("find", "events"));
    assert_eq!(code(&r), Some(Value::Int32(347)), "{r:?}");
    drop(node);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 025 FR-061, FR-065 on a node of four cores, whose new collections are spread over four
/// partitions (003 FR-012, D-186), each with its own collection number and range: the job archives
/// and releases the documents of every partition, not only those under the collection's first
/// number (drivers' battery `archive-release`, 1-12-2026: on the three-node cluster the job froze
/// and read the first partition alone, wrote a file of no rows and released nothing).
#[cfg(target_os = "linux")]
fn a_release_archives_and_releases_the_documents_of_every_partition() {
    let dir = std::env::temp_dir().join(format!("teseladb-archive-parts-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let node = node_with(&dir, false, NodeConfig { cores: Some(4), ..config(Vec::new()) });
    let mut c = Client::new(&node);
    // Created by `create`, as the battery does: a collection an insert creates is not spread.
    let r = c.run("app", Document::new().with("create", "events"));
    assert!(ok(&r), "{r:?}");
    seed(&mut c, "events");
    rule(&mut c, "events", true);
    archived(&mut c, "events", 5);
    let r = released(&mut c, "events");
    assert_eq!(count(&r, "n"), 0, "{r:?}");
    // Each dated document is refused as a new one below the cut, whatever its partition, and read
    // from the files with the local ones.
    for id in 0..5 {
        let r = c.run(
            "app",
            Document::new().with("delete", "events").with(
                "deletes",
                vec![Value::Document(
                    Document::new().with("q", Document::new().with("_id", id)).with("limit", 1_i32),
                )],
            ),
        );
        assert_eq!(write_error_code(&r), None, "{id}: {r:?}");
        assert_eq!(count(&r, "n"), 0, "the released document {id} is not seen by a write: {r:?}");
    }
    assert_eq!(found(&mut c, Document::new().with("find", "events")), 7);
    let dated = Document::new()
        .with("t", Document::new().with("$lt", Value::DateTime(JAN_2020 + 31 * DAY)));
    let filter = Document::new().with("find", "events").with("filter", dated);
    assert_eq!(found(&mut c, filter), 5);
    drop(node);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Waits until the range released the window of `coll` (seeded by [`seed`], archived and so
/// frozen already) and gives the last answer: a delete of the archived document `_id` 2 is no
/// longer refused by the cut (20, while the document is local, with its index entries) and finds
/// nothing. The job's figures (`archive_metrics`) are the process's, which the other cases running
/// in threads of this process share, so they say nothing of this collection.
#[cfg(target_os = "linux")]
fn released(c: &mut Client, coll: &str) -> Document {
    let delete = Document::new().with("q", Document::new().with("_id", 2)).with("limit", 1_i32);
    let end = std::time::Instant::now() + READY;
    loop {
        let r = c.run(
            "app",
            Document::new()
                .with("delete", coll)
                .with("deletes", vec![Value::Document(delete.clone())]),
        );
        if write_error_code(&r) != Some(Value::Int32(20)) {
            return r;
        }
        if std::time::Instant::now() >= end {
            // Why the window is still frozen to writes: what the job did (`corruptSkipped`, the windows released and
            // their index entries cleared) and the collection's archive (its entries and their marks).
            let job = teseladb_server::archive_metrics::document();
            let stats = archive_stats(c, coll);
            panic!(
                "timed out waiting for the release of the collection's window: job {job:?}, archive {stats:?}"
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Waits until the archive of the time series `coll` holds rows and no pass adds more: its
/// `Freeze` applied (the job archives only after it) and its window's files are all in the
/// manifest, which the reads hide its local buckets by.
#[cfg(target_os = "linux")]
fn archived_buckets(c: &mut Client, coll: &str) {
    let mut last = 0;
    until("the archive of the buckets", || {
        let rows = count(&archive_stats(c, coll), "rows");
        let settled = rows > 0 && rows == last;
        last = rows;
        if !settled {
            std::thread::sleep(Duration::from_millis(300));
        }
        settled.then_some(())
    });
}

/// The code of a refused write: in `writeErrors`, or the command's own.
#[cfg(target_os = "linux")]
fn refusal(r: &Document) -> Option<Value> {
    write_error_code(r).or_else(|| code(r))
}

/// Milliseconds since the epoch now.
#[cfg(target_os = "linux")]
fn now_ms() -> i64 {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
    i64::try_from(since.as_millis()).unwrap()
}

/// 025 FR-065 (`contracts/archive.md`: «un cubo se archiva cuando todas sus medidas quedan bajo el
/// corte»): a time series is frozen, hidden and released by the last measurement of each bucket
/// (`control.max` of its `timeField`). Before, the range froze on the top-level time field that a
/// bucket does not have: a measurement below the cut was written, and the compaction never freed
/// a bucket (that part: `teseladb-lsm/tests/released_gc.rs`).
#[cfg(target_os = "linux")]
fn a_released_time_series_freezes_and_hides_its_buckets_by_their_last_measurement() {
    let (node, dir) = node("ts");
    let mut c = Client::new(&node);
    let create = Document::new()
        .with("create", "ts")
        .with("timeseries", Document::new().with("timeField", "t"));
    let r = c.run("app", create);
    assert!(ok(&r), "{r:?}");
    let docs: Vec<Value> = (0..5)
        .map(|i| {
            Value::Document(
                Document::new()
                    .with("t", Value::DateTime(JAN_2020 + i64::from(i) * DAY))
                    .with("m", i),
            )
        })
        .collect();
    let r = c.run("app", Document::new().with("insert", "ts").with("documents", docs));
    assert!(ok(&r) && write_error_code(&r).is_none(), "{r:?}");
    // A time series' rule takes its `timeField`.
    let archive = Document::new().with("afterSeconds", 0_i64).with("release", true);
    until("the rule", || {
        let r =
            c.run("app", Document::new().with("collMod", "ts").with("archive", archive.clone()));
        ok(&r).then_some(())
    });
    archived_buckets(&mut c, "ts");
    // A measurement below the cut lands in a bucket whose last measurement is below it: refused.
    let old = Document::new().with("t", Value::DateTime(JAN_2020 + 3_600_000)).with("m", 9);
    let r = c.run(
        "app",
        Document::new().with("insert", "ts").with("documents", vec![Value::Document(old)]),
    );
    assert_eq!(refusal(&r), Some(Value::Int32(20)), "{r:?}");
    // One of now is written as usual.
    let new = Document::new().with("t", Value::DateTime(now_ms())).with("m", 10);
    let r = c.run(
        "app",
        Document::new().with("insert", "ts").with("documents", vec![Value::Document(new)]),
    );
    assert!(ok(&r) && write_error_code(&r).is_none(), "{r:?}");
    // The released buckets are read from the files: without the store their read fails.
    let away = dir.with_extension("away");
    std::fs::rename(&dir, &away).unwrap();
    forget(&dir);
    let r = c.run("app", Document::new().with("find", "ts"));
    assert_eq!(code(&r), Some(Value::Int32(6)), "{r:?}");
    std::fs::rename(&away, &dir).unwrap();
    let old = Document::new()
        .with("t", Document::new().with("$lt", Value::DateTime(JAN_2020 + 10 * DAY)));
    let cmd = Document::new().with("find", "ts").with("filter", old);
    assert_eq!(found(&mut c, cmd), 5, "every released measurement is still read");
    assert_eq!(found(&mut c, Document::new().with("find", "ts")), 6);
    drop(node);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 025 FR-065 (`contracts/archive.md`, «Lecturas»: `update`, `delete`, `findAndModify` see what
/// is local above the cut, «uno ya liberado no se ve»; an `_id` only the files have gives no
/// duplicate key): once the window is released (a collection without indexes has its entries
/// cleared by the `Release` itself), the writes do not see its documents; before, the leader saw
/// the local copy and refused the write with 20.
#[cfg(target_os = "linux")]
fn a_write_does_not_see_a_released_document() {
    let (node, dir) = node("writes");
    let mut c = Client::new(&node);
    seed(&mut c, "events");
    rule(&mut c, "events", true);
    archived(&mut c, "events", 5);
    // The delete of `_id` 2 is the wait's own: no longer refused by the cut, it deletes nothing.
    let r = released(&mut c, "events");
    assert!(ok(&r) && write_error_code(&r).is_none(), "{r:?}");
    assert_eq!(count(&r, "n"), 0, "{r:?}");
    let update = Document::new()
        .with("q", Document::new().with("_id", 3))
        .with("u", Document::new().with("$set", Document::new().with("x", 1_i32)));
    let r = c.run(
        "app",
        Document::new().with("update", "events").with("updates", vec![Value::Document(update)]),
    );
    assert!(ok(&r) && write_error_code(&r).is_none(), "{r:?}");
    assert_eq!(count(&r, "n"), 0, "{r:?}");
    let fam = Document::new()
        .with("findAndModify", "events")
        .with("query", Document::new().with("_id", 4))
        .with("update", Document::new().with("$set", Document::new().with("x", 1_i32)));
    let r = c.run("app", fam);
    assert!(ok(&r), "{r:?}");
    assert_eq!(r.get("value"), Some(&Value::Null), "{r:?}");
    // A new document takes the `_id` of a released one: no duplicate key, and it is the one read.
    let at = now_ms();
    let again = Document::new().with("_id", 1).with("t", Value::DateTime(at));
    let r = c.run(
        "app",
        Document::new().with("insert", "events").with("documents", vec![Value::Document(again)]),
    );
    assert!(ok(&r) && write_error_code(&r).is_none(), "{r:?}");
    let filter =
        Document::new().with("find", "events").with("filter", Document::new().with("_id", 1));
    let r = c.run("app", filter);
    let first = batch(&r, "firstBatch");
    assert!(
        matches!(first.as_slice(), [Value::Document(d)] if d.get("t") == Some(&Value::DateTime(at))),
        "{r:?}"
    );
    // The documents the writes did not see are still read from the files.
    assert_eq!(found(&mut c, Document::new().with("find", "events")), 7);
    drop(node);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 025 T157 (contracts/archive.md, «Lecturas»: «un plan por índice se completa con … los
/// ficheros liberados»): an index of a collection with released windows stays plannable, and
/// its reads take the entries the files' documents give; without the store the index read of
/// those documents fails with 6.
#[cfg(target_os = "linux")]
fn an_index_plan_over_a_released_window_takes_the_entries_of_its_files() {
    let (node, dir) = node("index");
    let mut c = Client::new(&node);
    // A window of a collection with indexes is cleaned (its index entries deleted, then `ClearedIndexes`) once the
    // range's GC threshold passed its `Release`: no read at a mark that still sees the local documents is left. The
    // threshold is «now − teselaHistoryRetention», 24 hours by default: a second of history lets it pass within the
    // test's wait, as a node with the default history cleans the window a day after its release.
    let window = Document::new().with("seconds", 1);
    let set = Document::new().with("teselaHistoryRetention", window);
    let r = c.run("admin", Document::new().with("setClusterParameter", set));
    assert!(ok(&r), "{r:?}");
    seed(&mut c, "events");
    let index = Document::new().with("key", Document::new().with("t", 1_i32)).with("name", "t_1");
    let r = c.run(
        "app",
        Document::new()
            .with("createIndexes", "events")
            .with("indexes", vec![Value::Document(index)]),
    );
    assert!(ok(&r), "{r:?}");
    rule(&mut c, "events", true);
    archived(&mut c, "events", 5);
    // With an index the window is released once its index entries are cleared.
    released(&mut c, "events");
    let dated = || {
        Document::new()
            .with("find", "events")
            .with(
                "filter",
                Document::new().with("t", Document::new().with("$gte", Value::DateTime(JAN_2020))),
            )
            .with("hint", "t_1")
    };
    let plan = c.run("app", Document::new().with("explain", dated()));
    assert!(format!("{plan:?}").contains("IXSCAN"), "{plan:?}");
    assert_eq!(found(&mut c, dated()), 5);
    let sorted = dated().with("sort", Document::new().with("t", -1_i32)).with("limit", 2_i32);
    let r = c.run("app", sorted);
    let first = batch(&r, "firstBatch");
    assert!(
        matches!(first.first(), Some(Value::Document(d)) if d.get("_id") == Some(&Value::Int32(4))),
        "{r:?}"
    );
    let away = dir.with_extension("away");
    std::fs::rename(&dir, &away).unwrap();
    forget(&dir);
    let r = c.run("app", dated());
    assert_eq!(code(&r), Some(Value::Int32(6)), "{r:?}");
    std::fs::rename(&away, &dir).unwrap();
    drop(node);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Waits until the store's folder holds `n` objects.
#[cfg(target_os = "linux")]
fn objects_become(dir: &std::path::Path, n: usize) {
    until("the objects", || (objects(dir).len() == n).then_some(()));
}

/// 025 T158 (FR-068, contracts/archive.md: «`purge` al quitar la regla borra los objetos de una
/// colección sin entradas liberadas. Con entradas liberadas se rechaza con 72»).
#[cfg(target_os = "linux")]
fn a_purge_deletes_the_objects_of_a_copy_and_is_refused_once_entries_were_released() {
    let (node, dir) = node("purge");
    let mut c = Client::new(&node);
    seed(&mut c, "copied");
    rule(&mut c, "copied", false);
    archived(&mut c, "copied", 5);
    assert!(!objects(&dir).is_empty());
    let purge = Document::new().with("purge", true);
    let r = c.run("app", Document::new().with("collMod", "copied").with("archive", purge.clone()));
    assert!(ok(&r), "{r:?}");
    objects_become(&dir, 0);
    assert_eq!(count(&archive_stats(&mut c, "copied"), "files"), 0);
    let job = teseladb_server::archive_metrics::document();
    assert!(count(&job, "droppedObjectsDeleted") >= 1, "{job:?}");
    // The documents stay local: a copy never hid them.
    assert_eq!(found(&mut c, Document::new().with("find", "copied")), 7);

    seed(&mut c, "released");
    rule(&mut c, "released", true);
    archived(&mut c, "released", 5);
    released(&mut c, "released");
    let r = c.run("app", Document::new().with("collMod", "released").with("archive", purge));
    assert_eq!(code(&r), Some(Value::Int32(72)), "{r:?}");
    drop(node);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 025 T158 (contracts/archive.md: «Borrar la colección borra sus objetos. Si el almacén no
/// responde, el manifiesto queda pendiente de borrado y una pasada lo reintenta»).
#[cfg(target_os = "linux")]
fn dropping_a_collection_deletes_its_objects_once_the_store_answers() {
    let (node, dir) = node("drop");
    let mut c = Client::new(&node);
    seed(&mut c, "events");
    rule(&mut c, "events", true);
    archived(&mut c, "events", 5);
    released(&mut c, "events");
    let written = objects(&dir).len();
    assert!(written >= 1);
    // A store that fails: its folder is a plain file, under which no object can be deleted.
    let away = dir.with_extension("away");
    std::fs::rename(&dir, &away).unwrap();
    std::fs::write(&dir, b"not a folder").unwrap();
    let r = c.run("app", Document::new().with("drop", "events"));
    assert!(ok(&r), "{r:?}");
    // Ten passes of the job (one every 100 ms) try the deletion and fail. The job's `storeErrors`
    // are the process's: another case's failing store would end a wait on them early.
    std::thread::sleep(Duration::from_secs(1));
    let job = teseladb_server::archive_metrics::document();
    assert!(count(&job, "storeErrors") >= 1, "{job:?}");
    assert_eq!(objects(&away).len(), written, "nothing was deleted while the store failed");
    std::fs::remove_file(&dir).unwrap();
    std::fs::rename(&away, &dir).unwrap();
    objects_become(&dir, 0);
    drop(node);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Decision of 30-11-2026 (FR-068): the objects of a dropped collection wait as a tombstone for
/// the cluster's backup retention (`teselaArchiveBackupRetention`), so that a backup taken before
/// the drop and restored within it still finds them; with the retention back at 0 they go.
#[cfg(target_os = "linux")]
fn a_dropped_collections_objects_wait_for_the_backup_retention() {
    let (node, dir) = node("tombstone");
    let mut c = Client::new(&node);
    let retention = |c: &mut Client, seconds: i64| {
        let value = Document::new().with("seconds", seconds);
        let set = Document::new().with("teselaArchiveBackupRetention", value);
        let r = c.run("admin", Document::new().with("setClusterParameter", set));
        assert!(ok(&r), "{r:?}");
    };
    retention(&mut c, 3_600);
    seed(&mut c, "events");
    rule(&mut c, "events", true);
    archived(&mut c, "events", 5);
    released(&mut c, "events");
    let written = objects(&dir).len();
    assert!(written >= 1);
    let r = c.run("app", Document::new().with("drop", "events"));
    assert!(ok(&r), "{r:?}");
    // Ten passes (one every 100 ms) within the hour of retention: nothing is deleted, not even
    // as garbage.
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(objects(&dir).len(), written, "the tombstone keeps the objects");
    retention(&mut c, 0);
    objects_become(&dir, 0);
    drop(node);
    let _ = std::fs::remove_dir_all(&dir);
}

/// `teseladb admin` against `node`'s administration port.
#[cfg(target_os = "linux")]
fn admin(node: &Node, args: &[&str]) -> (i32, String, String) {
    let at = node.admin_addr().expect("the administration port").to_string();
    let argv: Vec<String> =
        ["admin", "--node", at.as_str()].iter().chain(args).map(|s| (*s).to_owned()).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = teseladb_server::run(&argv, &mut out, &mut err, &|| true);
    (code, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
}

/// The documents of `coll`, or `None` while the node cannot answer.
#[cfg(target_os = "linux")]
fn try_found(c: &mut Client, coll: &str) -> Option<usize> {
    let r = c.run("app", Document::new().with("find", coll));
    ok(&r).then(|| batch(&r, "firstBatch").len())
}

/// The objects of the store's folder, sorted.
#[cfg(target_os = "linux")]
fn sorted_objects(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut found = objects(dir);
    found.sort();
    found
}

/// 025 T158 (FR-068, contracts/archive.md: «Un clúster restaurado de una copia de seguridad lee
/// los objetos del clúster original y nunca los borra»): a backup of a collection whose window was
/// released carries its manifest and its declared SQL schema, and notes that the objects stay in
/// the store; the cluster restored from it reads the released documents from the original's
/// objects, and neither its job nor the drop of the collection deletes any of them.
#[cfg(target_os = "linux")]
fn a_restored_cluster_reads_the_original_objects_and_never_deletes_them() {
    let dir = std::env::temp_dir().join(format!("teseladb-archive-restore-{}", std::process::id()));
    let out = dir.with_extension("backup");
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&out);
    std::fs::create_dir_all(&dir).unwrap();
    let node = node_on(&dir, true);
    let mut c = Client::new(&node);
    seed(&mut c, "events");
    let schema = Document::new().with("version", 1_i32).with(
        "jsonSchema",
        Document::new().with("bsonType", "object").with(
            "properties",
            Document::new().with("name", Document::new().with("bsonType", "string")),
        ),
    );
    let r = c.run("app", Document::new().with("sqlSetSchema", "events").with("schema", schema));
    assert!(ok(&r), "{r:?}");
    rule(&mut c, "events", true);
    archived(&mut c, "events", 5);
    released(&mut c, "events");
    let written = sorted_objects(&dir);
    assert!(!written.is_empty());

    let (status, text, err) =
        admin(&node, &["backup", "--at", "now", "--out", out.to_str().unwrap()]);
    assert_eq!(status, 0, "{text}{err}");
    let manifest = std::fs::read(out.join("manifest.bson")).expect("manifest.bson");
    let m = Document::from(teseladb_bson::RawDoc::from_bytes(&manifest).unwrap());
    let Some(Value::Document(note)) = m.get("archive") else { panic!("no note: {m:?}") };
    assert_eq!(count(note, "collections"), 1, "{note:?}");
    assert_eq!(count(note, "objects") as usize, written.len(), "{note:?}");
    assert!(matches!(note.get("note"), Some(Value::String(_))), "{note:?}");
    drop(node);

    // A new cluster on the same store takes the backup.
    let fresh = node_on(&dir, true);
    let (status, text, err) = admin(&fresh, &["restore", "--from", out.to_str().unwrap()]);
    assert_eq!(status, 0, "{text}{err}");
    let mut c = Client::new(&fresh);
    until("the restored documents", || (try_found(&mut c, "events") == Some(7)).then_some(()));
    assert_eq!(count(&archive_stats(&mut c, "events"), "rows"), 5, "the restored manifest");
    // The released documents are read from the original's objects: without the store they fail.
    let away = dir.with_extension("away");
    std::fs::rename(&dir, &away).unwrap();
    forget(&dir);
    let by_id =
        Document::new().with("find", "events").with("filter", Document::new().with("_id", 2));
    let r = c.run("app", by_id.clone());
    assert_eq!(code(&r), Some(Value::Int32(6)), "{r:?}");
    std::fs::rename(&away, &dir).unwrap();
    assert_eq!(found(&mut c, by_id), 1);
    let r = c.run("app", Document::new().with("sqlGetSchema", "events"));
    assert!(ok(&r), "{r:?}");
    assert_eq!(r.get("source"), Some(&Value::from("declared")), "{r:?}");
    assert!(format!("{r:?}").contains("name"), "the declared property: {r:?}");

    // Several passes of the restored cluster's job, and the drop of the collection: the
    // original's objects stay.
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(sorted_objects(&dir), written, "the job deleted an object of the original");
    // Nor did it release or take out an entry of the original: the restored range has no window
    // of its own, and a refused `Release` would have removed the entry.
    let stats = archive_stats(&mut c, "events");
    assert_eq!(count(&stats, "rows"), 5, "{stats:?}");
    assert_eq!(count(&stats, "files") as usize, written.len(), "{stats:?}");
    assert_eq!(found(&mut c, Document::new().with("find", "events")), 7);
    let r = c.run("app", Document::new().with("drop", "events"));
    assert!(ok(&r), "{r:?}");
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(sorted_objects(&dir), written, "the drop deleted an object of the original");
    drop(fresh);
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&out);
}

/// The node's `/metrics` at `at` as text.
#[cfg(target_os = "linux")]
fn metrics_text(at: &str) -> String {
    use teseladb_server::admin_http::{Method, request};
    let (status, body) = request(at, Method::Get, "/metrics", b"").expect("the metrics");
    assert_eq!(status, 200);
    String::from_utf8(body).expect("text")
}

/// The value of the sample `name` (with its labels) of `text`.
#[cfg(target_os = "linux")]
fn sample_of(text: &str, name: &str) -> f64 {
    text.lines()
        .find_map(|l| l.strip_prefix(name)?.strip_prefix(' ')?.trim().parse().ok())
        .unwrap_or_else(|| panic!("{name} in {text}"))
}

/// The sample `name{collection="app.<coll>"}` of the node's `/metrics` at `at`, or `None` while it has none.
#[cfg(target_os = "linux")]
fn collection_sample(at: &str, name: &str, coll: &str) -> Option<f64> {
    use teseladb_server::admin_http::{Method, request};
    let (status, body) = request(at, Method::Get, "/metrics", b"").ok()?;
    assert_eq!(status, 200);
    let prefix = format!("{name}{{collection=\"app.{coll}\"}} ");
    String::from_utf8(body).ok()?.lines().find_map(|l| l.strip_prefix(&prefix)?.trim().parse().ok())
}

/// 025 FR-086 (`contracts/options-metrics.md`): the node's `/metrics` gives the archive of each collection with a
/// manifest, labelled by its namespace: its files and bytes as `collStats.archive` gives them, the rows archived,
/// the bytes released from local storage once the window is released, and the writes refused below the cut. The
/// series the measures of the cold tier wait on (025 T162).
#[cfg(target_os = "linux")]
fn the_metrics_give_each_collection_s_archive_and_what_it_released() {
    let dir = std::env::temp_dir().join(format!("teseladb-archive-metrics-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let node = node_on(&dir, true);
    let at = node.admin_addr().expect("the administration port").to_string();
    let mut c = Client::new(&node);
    seed(&mut c, "metered");
    assert_eq!(
        collection_sample(&at, "teseladb_archive_rows_total", "metered"),
        None,
        "no manifest yet"
    );
    rule(&mut c, "metered", true);
    let stats = archived(&mut c, "metered", 5);
    released(&mut c, "metered");
    let old = Document::new().with("_id", 60).with("t", Value::DateTime(JAN_2020));
    let r = c.run(
        "app",
        Document::new().with("insert", "metered").with("documents", vec![Value::Document(old)]),
    );
    assert_eq!(write_error_code(&r), Some(Value::Int32(20)), "{r:?}");
    let released_bytes = until("the released bytes in the metrics", || {
        collection_sample(&at, "teseladb_archive_released_bytes_total", "metered")
            .filter(|b| *b > 0.0)
    });
    assert_eq!(collection_sample(&at, "teseladb_archive_rows_total", "metered"), Some(5.0));
    let files = collection_sample(&at, "teseladb_archive_files", "metered").expect("files");
    let bytes = collection_sample(&at, "teseladb_archive_bytes", "metered").expect("bytes");
    assert_eq!(files as i64, count(&stats, "files"), "{stats:?}");
    assert_eq!(bytes as i64, count(&stats, "bytes"), "{stats:?}");
    assert!(released_bytes <= bytes, "{released_bytes} released of {bytes}");
    let refused =
        collection_sample(&at, "teseladb_archive_frozen_writes_total", "metered").expect("refused");
    assert!(refused >= 1.0, "the refused write was not counted: {refused}");
    // The job's figures and the store's requests (a `file://` store counts its requests too), with their labels.
    let text = metrics_text(&at);
    let job = |figure: &str| {
        sample_of(&text, &format!("teseladb_archive_job_total{{figure=\"{figure}\"}}"))
    };
    assert!(job("filesWritten") >= files, "{text}");
    assert!(job("rowsWritten") >= 5.0, "{text}");
    assert!(job("releases") >= 1.0, "{text}");
    assert_eq!(job("storeErrors"), 0.0, "{text}");
    let puts = sample_of(&text, "teseladb_objstore_requests_total{op=\"put\",result=\"ok\"}")
        + sample_of(
            &text,
            "teseladb_objstore_requests_total{op=\"complete_upload\",result=\"ok\"}",
        );
    assert!(puts >= files, "each file went to the store: {text}");
    let timed = sample_of(&text, "teseladb_objstore_request_micros_count{op=\"put\"}")
        + sample_of(&text, "teseladb_objstore_request_micros_count{op=\"complete_upload\"}");
    assert!(timed >= files, "each request is timed: {text}");
    assert!(
        text.lines()
            .any(|l| l
                .starts_with("teseladb_objstore_request_micros_bucket{op=\"put\",le=\"+Inf\"} ")),
        "{text}"
    );
    let r = c.run("admin", Document::new().with("serverStatus", 1_i32));
    let Some(Value::Document(archive)) = r.get("archive") else { panic!("no archive in {r:?}") };
    let rows = match archive.get("rowsWritten") {
        Some(Value::Int64(n)) => *n,
        other => panic!("rowsWritten is {other:?} in {archive:?}"),
    };
    assert!(rows >= 5, "{archive:?}");
    assert!(
        archive.get("filesWritten").is_some() && archive.get("storeErrors").is_some(),
        "{archive:?}"
    );
    drop(node);
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(not(target_os = "linux"))]
fn main() {}
