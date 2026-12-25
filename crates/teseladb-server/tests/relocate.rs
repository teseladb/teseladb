//! A range moves to another core of its node (007 T020, FR-011, plan «Cambio de núcleo»):
//! `teseladb admin range relocate` records the intent in Group 0, the range's log moves it, its
//! rows stay readable and writable throughout, and Group 0's descriptor ends with the new core.
//! Over real files the moved range survives a restart on its new core.
#![cfg(target_os = "linux")]

mod common;
#[path = "common/ranges.rs"]
mod ranges;
#[path = "common/rel_client.rs"]
mod rel_client;

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use common::{DataDir, READY, config, local, until};
use ranges::{admin, core_of, of_table, relocate};
use rel_client::Client;
use teseladb_io::engine::disk::DiskPlace;
use teseladb_lsm::LsmConfig;
use teseladb_server::node::{Node, NodeConfig, lock_dir};

const COUNT: &str = "select count(*) from t";

fn with_admin() -> NodeConfig {
    NodeConfig { admin_listen: Some(local()), ..config(Vec::new()) }
}

fn admin_of(node: &Node) -> String {
    node.admin_addr().unwrap().to_string()
}

/// The range that holds the first rows of the table, and its core.
fn placed(at: &str) -> (u64, u16) {
    until("the range of the table", || {
        let id = *of_table(at, "t").ok()?.first()?;
        Some((id, core_of(at, id)?))
    })
}

fn moves(at: &str, id: u64, core: u16) {
    let (code, _, err) = relocate(at, id, core);
    assert_eq!(code, 0, "{err}");
    until("the range on its new core", || (core_of(at, id) == Some(core)).then_some(()));
}

#[test]
fn a_range_moves_to_another_core_with_its_rows() {
    let n = Node::start(with_admin(), DiskPlace::Memory, None).unwrap();
    assert!(n.wait_ready(READY));
    let at = admin_of(&n);
    let mut c = Client::of(&n);
    c.run("create table t (a int primary key, b int)");
    c.run("insert into t select i, i * 10 from generate_series(0, 49) i");
    let (id, from) = placed(&at);
    let to = 1 - from;
    // Refused: the range's own core, a core the node lacks, an unknown range.
    for core in [from, 7] {
        let (code, _, err) = relocate(&at, id, core);
        assert_eq!(code, 1, "core {core}: {err}");
    }
    let (code, _, err) = relocate(&at, 77, 0);
    assert_eq!((code, err.as_str()), (1, "teseladb admin: no range 77\n"));
    let (code, out, err) = relocate(&at, id, to);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("\"ok\""), "{out}");
    until("the range on its new core", || (core_of(&at, id) == Some(to)).then_some(()));
    assert_eq!(c.one(COUNT), "50");
    c.run("insert into t select i, i * 10 from generate_series(50, 59) i");
    assert_eq!(c.one(COUNT), "60");
    // And back, which needs the copy the first move left on the old core gone.
    moves(&at, id, from);
    assert_eq!(c.one(COUNT), "60");
    n.stop();
}

#[test]
fn relocate_without_a_core_is_a_usage_error() {
    for args in [&["range", "relocate", "1"][..], &["range", "relocate", "1", "--core", "x"]] {
        let (code, _, err) = admin("127.0.0.1:1", args);
        assert_eq!(code, 2, "{args:?}: {err}");
    }
}

/// What tells a hard link from a copy: inode, size and modification time.
type FileId = (u64, u64, std::time::SystemTime);

/// The SST files under `dir`, each with its [`FileId`].
fn sst_files(dir: &Path) -> Vec<FileId> {
    use std::os::unix::fs::MetadataExt;
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = fs::read_dir(&d) else { continue };
        for e in entries.flatten() {
            let path = e.path();
            let Ok(m) = fs::metadata(&path) else { continue };
            if m.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|x| x == "sst") {
                out.push((m.ino(), m.size(), m.modified().unwrap()));
            }
        }
    }
    out
}

/// The cores of a node over real files share them: the moved range's whole files go to its new
/// core as hard links (004 FR-033). Small memtables and files leave most of the range in files
/// that hold nothing else, and at least one of them reaches the new core as the same inode,
/// unread and unwritten.
#[test]
fn a_moved_range_survives_a_restart_on_its_new_core() {
    const ROWS: usize = 1500;
    let dir = DataDir::new("relocate");
    let lsm = LsmConfig {
        memtable_bytes: 64 << 10,
        target_file_bytes: 32 << 10,
        block_bytes: 4 << 10,
        l1_bytes: 128 << 10,
        ..LsmConfig::default()
    };
    let start = || {
        let cfg = NodeConfig { shared_files: true, lsm: lsm.clone(), ..with_admin() };
        let lock = Some(lock_dir(&dir.0).unwrap());
        let n = Node::start(cfg, DiskPlace::Files(dir.0.clone()), lock).unwrap();
        assert!(n.wait_ready(READY));
        n
    };
    let n = start();
    let at = admin_of(&n);
    let mut c = Client::of(&n);
    c.run("create table t (a int primary key, b text)");
    // Rows of about 1 KiB, enough to fill several small files.
    for k in (0..ROWS).step_by(100) {
        let last = k + 99;
        c.run(&format!(
            "insert into t select i, repeat('x', 1000) from generate_series({k}, {last}) i"
        ));
    }
    let (id, from) = placed(&at);
    let to = 1 - from;
    let from_dir = dir.0.join(teseladb_raftlog::paths::core_dir(from));
    let to_dir = dir.0.join(teseladb_raftlog::paths::core_dir(to));
    // The flushes and compactions of the inserts settle: the same files for a second.
    let mut last = Vec::new();
    let before = until("the files of the range settled on its core", || {
        std::thread::sleep(Duration::from_secs(1));
        let mut files = sst_files(&from_dir);
        files.sort();
        let settled = files.len() >= 4 && files == last;
        last = files.clone();
        settled.then_some(files)
    });
    moves(&at, id, to);
    let linked = sst_files(&to_dir).iter().filter(|id| before.contains(id)).count();
    assert!(
        linked > 0,
        "no file of the range reached core {to} as a link: {before:?} {:?}",
        sst_files(&to_dir)
    );
    assert_eq!(c.one(COUNT), ROWS.to_string());
    drop(c);
    n.stop();
    let n = start();
    let at = admin_of(&n);
    assert_eq!(until("the range", || core_of(&at, id)), to);
    let mut c = Client::of(&n);
    assert_eq!(c.one(COUNT), ROWS.to_string());
    // And back, with what the first move linked now in the files of the new core.
    moves(&at, id, from);
    assert_eq!(c.one(COUNT), ROWS.to_string());
    n.stop();
}

/// Writes keep answering while their range changes cores (007 FR-011): the core that is to hand
/// the range over refuses new writes of it before proposing them, so none lands after the
/// `Relocate` entry with its outcome unknown, and the node sends them again to the range's new
/// core (H-025 of the native tests: 25 of them failed with «interrupted at shutdown» under YCSB-A
/// while the ranges moved).
#[test]
fn writes_keep_answering_while_their_range_changes_cores() {
    let n = Node::start(with_admin(), DiskPlace::Memory, None).unwrap();
    assert!(n.wait_ready(READY));
    let at = admin_of(&n);
    let mut c = Client::of(&n);
    c.run("create table t (a int primary key, b int)");
    c.run("insert into t select i, i * 10 from generate_series(0, 9) i");
    let (id, from) = placed(&at);
    let stop = Arc::new(AtomicBool::new(false));
    // Eight writers, as YCSB-A's clients: each inserts its own rows and updates them.
    let writers: Vec<_> = (0..8)
        .map(|k| {
            let stop = stop.clone();
            let mut w = Client::of(&n);
            std::thread::spawn(move || {
                let (mut sent, mut failed) = (0, Vec::new());
                let mut a = 1_000 + k * 100_000;
                while !stop.load(Ordering::Acquire) {
                    for text in [
                        format!("insert into t values ({a}, {})", a * 10),
                        format!("update t set b = {a} where a = {a}"),
                    ] {
                        failed.extend(w.attempt(&text).err().map(|e| format!("{text}: {e}")));
                        sent += 1;
                    }
                    a += 1;
                }
                (sent, failed)
            })
        })
        .collect();
    for core in [1 - from, from, 1 - from, from, 1 - from, from, 1 - from, from] {
        // A split by load, which the writers bring about, keeps the range busy for a moment.
        until("the core change accepted", || {
            let (code, _, err) = relocate(&at, id, core);
            assert!(code == 0 || err.contains("RangeBusy"), "{err}");
            (code == 0).then_some(())
        });
        until("the range on its core", || (core_of(&at, id) == Some(core)).then_some(()));
    }
    stop.store(true, Ordering::Release);
    let (mut sent, mut failed) = (0, Vec::new());
    for w in writers {
        let (s, f) = w.join().unwrap();
        sent += s;
        failed.extend(f);
    }
    assert!(sent > 0);
    assert!(failed.is_empty(), "{} of {sent} writes failed: {:?}", failed.len(), failed.first());
    // Each one left its row, with what the update put in it.
    assert_eq!(c.one("select count(*) from t where a >= 1000 and b = a"), (sent / 2).to_string());
    n.stop();
}
