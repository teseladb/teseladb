//! Atomic snapshots per group and WAL release.
mod common;

use common::*;
use teseladb_raftlog::format::wal::EntryKind;
use teseladb_raftlog::{
    CoreStore, Disk, HardState, LogEntry, LogGap, MemDisk, ReleaseProvider, SimDisk, SimDiskConfig,
    SnapshotMeta, StorageConfig, StorageError, paths,
};
use teseladb_types::{Bytes, Durability, GroupId, Nanos, Rng};

fn e(index: u64, len: usize) -> LogEntry {
    LogEntry {
        index,
        term: 1,
        kind: EntryKind::Normal,
        data: Bytes::from_vec(vec![(index % 251) as u8; len]),
    }
}

fn snap(index: u64) -> SnapshotMeta {
    SnapshotMeta { index, term: 1, conf: Bytes::from(format!("conf-{index}")) }
}

fn wal_segments(disk: &mut dyn Disk) -> usize {
    disk.list(&paths::wal_dir(0)).unwrap_or_default().len()
}

#[test]
#[expect(
    clippy::many_single_char_names,
    reason = "one letter per store, disk and group of the case"
)]
fn snapshot_compacts_log_and_survives_restart() {
    let cfg = small_cfg();
    let mut disk = MemDisk::new();
    let mut s = recover(&cfg, &mut disk);
    let mut now = Nanos::ZERO;
    let g = GroupId(1);
    s.create_group(g, Bytes::from("c0"), Durability::Strict).expect("create_group succeeds");
    s.append_raft(
        g,
        &(1..=10).map(|i| e(i, 50)).collect::<Vec<_>>(),
        Some(HardState { term: 1, vote: 2, commit: 8 }),
        Durability::Strict,
    )
    .expect("append_raft succeeds");
    settle(&mut s, &mut disk, &mut now);
    let t = s.save_snapshot(g, snap(8), Bytes::from("estado-8")).expect("save_snapshot succeeds");
    assert!(matches!(
        s.save_snapshot(GroupId(9), snap(1), Bytes::new()),
        Err(StorageError::Invalid(_))
    ));
    let c = settle(&mut s, &mut disk, &mut now);
    assert_eq!(ok_tickets(&c), vec![t]);
    assert_eq!(s.entries(g, 1, 3, u64::MAX), Err(LogGap::Compacted { first: 9 }));
    assert_eq!(s.entries(g, 9, 11, u64::MAX).expect("entries succeeds").len(), 2);
    assert!(matches!(s.save_snapshot(g, snap(8), Bytes::new()), Err(StorageError::Invalid(_))));
    // Reading the snapshot.
    let (meta, tok) = s.load_snapshot(g).expect("load_snapshot succeeds");
    assert_eq!((meta.index, meta.conf.clone()), (8, Bytes::from("conf-8")));
    let c = s.run_io(&mut disk, now);
    assert_eq!(c.snapshots, vec![(tok, Ok((snap(8), Bytes::from("estado-8"))))]);
    assert!(s.load_snapshot(GroupId(9)).is_none());

    let (mut s2, rec) = CoreStore::recover(&cfg, 0, &mut disk).expect("recover succeeds");
    let r = &rec.groups[0];
    assert_eq!(r.snapshot, Some(snap(8)));
    assert_eq!(r.last_index, 10);
    assert_eq!(r.hard_state, HardState { term: 1, vote: 2, commit: 8 });
    assert_eq!(s2.entries(g, 9, 11, u64::MAX).expect("entries succeeds"), &[e(9, 50), e(10, 50)]);
    let (_, tok) = s2.load_snapshot(g).expect("load_snapshot succeeds");
    let c = s2.run_io(&mut disk, now);
    assert_eq!(c.snapshots[0], (tok, Ok((snap(8), Bytes::from("estado-8")))));
}

/// The entries of a batch are acknowledged while a snapshot's file is still being written and
/// synced (012 FR-042): the file is maintenance beside the batches, and only its own ticket
/// waits for it. In a batch of its own the write kept the batches after it waiting for the sync
/// of the file and of its directory.
#[test]
fn a_batch_is_acknowledged_while_a_snapshot_s_file_is_synced() {
    let cfg = small_cfg();
    let mut disk = MemDisk::new();
    let mut s = recover(&cfg, &mut disk);
    let mut now = Nanos::ZERO;
    let g = GroupId(1);
    s.create_group(g, Bytes::from("c0"), Durability::Strict).expect("create_group succeeds");
    let first: Vec<LogEntry> = (1..=4).map(|i| e(i, 50)).collect();
    s.append_raft(g, &first, None, Durability::Strict).expect("append_raft succeeds");
    settle(&mut s, &mut disk, &mut now);
    let saved =
        s.save_snapshot(g, snap(3), Bytes::from("state-3")).expect("save_snapshot succeeds");
    let appended =
        s.append_raft(g, &[e(5, 50)], None, Durability::Strict).expect("append_raft succeeds");
    // The disk runs everything but the sync of the snapshot's file, which it holds.
    let snapshots = paths::group_snapshot(0, g, 3).parent().expect("a directory").to_path_buf();
    let mut file = None;
    let mut held = None;
    let mut done = Vec::new();
    for _ in 0..200 {
        now = now + Nanos::from_millis(1);
        s.on_tick(now);
        let Some(op) = s.poll_io(now) else { continue };
        match &op {
            teseladb_raftlog::IoOp::Create { file: id, path, .. }
                if path.starts_with(&snapshots) =>
            {
                file = Some(*id);
            }
            teseladb_raftlog::IoOp::Sync { file: id, .. } if Some(*id) == file => {
                held = Some(op);
                continue;
            }
            _ => {}
        }
        let d = disk.execute(op);
        done.extend(s.on_io_done(d, now).tickets);
    }
    assert!(held.is_some(), "the snapshot's file reached its sync");
    assert!(done.contains(&(appended, Ok(()))), "the entry waited for the snapshot's file");
    assert!(!done.iter().any(|(t, _)| *t == saved), "the snapshot is not durable yet");
    assert_eq!(s.entries(g, 1, 6, u64::MAX).expect("the log is whole until then").len(), 5);
    // Its sync done, the file is renamed, its directory synced and the log compacted.
    let d = disk.execute(held.expect("checked above"));
    done.extend(s.on_io_done(d, now).tickets);
    let c = settle(&mut s, &mut disk, &mut now);
    done.extend(c.tickets);
    assert!(done.contains(&(saved, Ok(()))));
    assert_eq!(s.entries(g, 1, 3, u64::MAX), Err(LogGap::Compacted { first: 4 }));
    // What a restart finds is the snapshot and the entries after it.
    let (s2, rec) = CoreStore::recover(&cfg, 0, &mut disk).expect("recover succeeds");
    assert_eq!(rec.groups[0].snapshot, Some(snap(3)));
    assert_eq!(s2.entries(g, 4, 6, u64::MAX).expect("entries succeeds"), &[e(4, 50), e(5, 50)]);
}

/// The entries a group shed are still in its WAL: a restart reads them back whole, and a
/// snapshot compacts the log over them as over any other (012 FR-043).
#[test]
fn shed_entries_come_back_from_the_wal_after_a_restart() {
    let cfg = small_cfg();
    let mut disk = MemDisk::new();
    let mut s = recover(&cfg, &mut disk);
    let mut now = Nanos::ZERO;
    let g = GroupId(1);
    s.create_group(g, Bytes::from("c0"), Durability::Strict).expect("create_group succeeds");
    let all: Vec<LogEntry> = (1..=8).map(|i| e(i, 200)).collect();
    s.append_raft(g, &all, None, Durability::Strict).expect("append_raft succeeds");
    settle(&mut s, &mut disk, &mut now);
    let held = s.entries_bytes();
    s.shed(g, 5);
    assert_eq!(s.shed_index(g), 5);
    assert_eq!(s.entries_bytes(), held - 5 * 200);
    assert_eq!(s.entries(g, 3, 9, u64::MAX), Err(LogGap::Compacted { first: 6 }));
    assert_eq!(s.entries(g, 6, 9, u64::MAX).expect("entries succeeds"), &all[5..]);
    // A snapshot inside what was shed, then one past it.
    s.save_snapshot(g, snap(3), Bytes::from("state-3")).expect("save_snapshot succeeds");
    settle(&mut s, &mut disk, &mut now);
    assert_eq!(s.shed_index(g), 5);
    assert_eq!(s.entries(g, 4, 9, u64::MAX), Err(LogGap::Compacted { first: 6 }));
    // After a restart the log has every entry above the snapshot again, with its data.
    let (mut s2, rec) = CoreStore::recover(&cfg, 0, &mut disk).expect("recover succeeds");
    assert_eq!(rec.groups[0].snapshot, Some(snap(3)));
    assert_eq!(s2.shed_index(g), 0);
    assert_eq!(s2.entries(g, 4, 9, u64::MAX).expect("entries succeeds"), &all[3..]);
    s2.save_snapshot(g, snap(7), Bytes::from("state-7")).expect("save_snapshot succeeds");
    settle(&mut s2, &mut disk, &mut now);
    assert_eq!(s2.entries(g, 8, 9, u64::MAX).expect("entries succeeds"), &all[7..]);
}

#[test]
fn keeps_two_snapshots_and_removes_older_ones() {
    let cfg = small_cfg();
    let mut disk = MemDisk::new();
    let mut s = recover(&cfg, &mut disk);
    let mut now = Nanos::ZERO;
    let g = GroupId(3);
    s.create_group(g, Bytes::new(), Durability::Strict).expect("create_group succeeds");
    for round in 1..=5u64 {
        s.append_raft(g, &[e(round, 10)], None, Durability::Strict).expect("append_raft succeeds");
        s.save_snapshot(g, snap(round), Bytes::from(format!("s{round}")))
            .expect("save_snapshot succeeds");
        settle(&mut s, &mut disk, &mut now);
    }
    let snaps = disk.list(&paths::snap_dir(0)).expect("list succeeds");
    assert_eq!(snaps.len(), 2, "{snaps:?}");
    // Deleting the group deletes its snapshots.
    s.delete_group(g).expect("delete_group succeeds");
    settle(&mut s, &mut disk, &mut now);
    assert!(disk.list(&paths::snap_dir(0)).unwrap_or_default().is_empty());
}

#[test]
fn wal_stays_bounded_with_periodic_snapshots() {
    let cfg = small_cfg(); // 1 MiB WAL segments
    let mut disk = MemDisk::new();
    let mut s = recover(&cfg, &mut disk);
    let mut now = Nanos::ZERO;
    let groups: Vec<GroupId> = (0..8).map(GroupId).collect();
    for &g in &groups {
        s.create_group(g, Bytes::new(), Durability::Strict).expect("create_group succeeds");
    }
    let mut max_segments = 0;
    // 40 MiB of entries in total, with a snapshot of each group every ~1 MiB.
    for round in 1..=400u64 {
        for &g in &groups {
            s.append_raft(g, &[e(round, 12_000)], None, Durability::Strict)
                .expect("append_raft succeeds");
            if round % 10 == 0 {
                s.save_snapshot(g, snap(round), Bytes::from("x")).expect("save_snapshot succeeds");
            }
        }
        settle(&mut s, &mut disk, &mut now);
        max_segments = max_segments.max(wal_segments(&mut disk));
    }
    assert!(max_segments <= 4, "the WAL reached {max_segments} segments");
    let (s2, rec) = CoreStore::recover(&cfg, 0, &mut disk).expect("recover succeeds");
    for r in &rec.groups {
        assert_eq!(r.last_index, 400);
        assert_eq!(r.snapshot.as_ref().expect("as_ref succeeds").index, 400);
    }
    drop(s2);
}

#[test]
fn wal_stays_bounded_across_restarts() {
    // Regression: segments of earlier lives were not registered on recovery, so they were never
    // released and release stopped being prefix-based (a segment after other retained ones was
    // deleted and the batch chain was broken).
    let cfg = small_cfg();
    let mut disk = MemDisk::new();
    let groups: Vec<GroupId> = (0..4).map(GroupId).collect();
    let mut index = 0u64;
    for life in 0..12 {
        let mut s = recover(&cfg, &mut disk);
        let mut now = Nanos::ZERO;
        for &g in &groups {
            if s.group(g).is_none() {
                s.create_group(g, Bytes::new(), Durability::Strict).expect("create_group succeeds");
            }
        }
        for _ in 0..60 {
            index += 1;
            for &g in &groups {
                s.append_raft(g, &[e(index, 12_000)], None, Durability::Strict)
                    .expect("append_raft succeeds");
                if index.is_multiple_of(10) {
                    s.save_snapshot(g, snap(index), Bytes::from("x"))
                        .expect("save_snapshot succeeds");
                }
            }
            settle(&mut s, &mut disk, &mut now);
        }
        let n = wal_segments(&mut disk);
        assert!(n <= 5, "life {life}: {n} WAL segments");
    }
    let (_, rec) = CoreStore::recover(&cfg, 0, &mut disk).expect("recover succeeds");
    for r in &rec.groups {
        assert_eq!(r.last_index, index);
    }
}

#[test]
fn idle_group_state_survives_wal_release() {
    let cfg = small_cfg();
    let mut disk = MemDisk::new();
    let mut s = recover(&cfg, &mut disk);
    let mut now = Nanos::ZERO;
    let (idle, busy) = (GroupId(1), GroupId(2));
    s.create_group(idle, Bytes::from("idle"), Durability::Strict).expect("create_group succeeds");
    s.create_group(busy, Bytes::new(), Durability::Strict).expect("create_group succeeds");
    // The idle group votes in term 7 and writes nothing else.
    s.append_raft(
        idle,
        &[e(1, 10)],
        Some(HardState { term: 7, vote: 3, commit: 1 }),
        Durability::Strict,
    )
    .expect("append_raft succeeds");
    s.save_snapshot(idle, snap(1), Bytes::from("i")).expect("save_snapshot succeeds");
    settle(&mut s, &mut disk, &mut now);
    for round in 1..=300u64 {
        s.append_raft(busy, &[e(round, 20_000)], None, Durability::Strict)
            .expect("append_raft succeeds");
        if round % 20 == 0 {
            s.save_snapshot(busy, snap(round), Bytes::new()).expect("save_snapshot succeeds");
        }
        settle(&mut s, &mut disk, &mut now);
    }
    assert!(wal_segments(&mut disk) <= 4);
    // After restarting the vote is still there (it cannot vote again in term 7).
    let (s2, rec) = CoreStore::recover(&cfg, 0, &mut disk).expect("recover succeeds");
    let r = rec.groups.iter().find(|g| g.id == idle).expect("find succeeds");
    assert_eq!(r.hard_state, HardState { term: 7, vote: 3, commit: 1 });
    assert_eq!(r.conf, Bytes::from("conf-1"));
    assert_eq!(s2.hard_state(idle).expect("hard_state succeeds").vote, 3);
}

/// Production, dev shared cluster, 28-11-2026: one range of a node wrote no more entries after a
/// few that went past its snapshot (entries of leaders whose terms never committed them), so it
/// never took another snapshot. Its entries in the oldest WAL segment held that segment and every
/// one after it: the WAL grew to 795 segments while every other range had its snapshots. The WAL
/// writes such a group's small tail again in its active segment, and the old segments go.
#[test]
fn a_quiet_group_with_entries_past_its_snapshot_does_not_hold_the_wal() {
    // 1 MiB WAL segments, filled by the bytes written in clear.
    let cfg = StorageConfig { compress_wal: false, ..small_cfg() };
    let mut disk = MemDisk::new();
    let mut s = recover(&cfg, &mut disk);
    let mut now = Nanos::ZERO;
    let (busy, quiet, stale) = (GroupId(1), GroupId(2), GroupId(3));
    for g in [busy, quiet, stale] {
        s.create_group(g, Bytes::new(), Durability::Strict).expect("create_group succeeds");
    }
    // The quiet group: three entries, a snapshot of the first, and nothing more.
    let entries: Vec<LogEntry> = (1..=3).map(|i| e(i, 100)).collect();
    s.append_raft(quiet, &entries, None, Durability::Strict).expect("append_raft succeeds");
    s.save_snapshot(quiet, snap(1), Bytes::new()).expect("save_snapshot succeeds");
    // The stale group: five entries of term 1 whose last three a later leader replaced by one of
    // term 2; the segment still says it holds index 5 of the group.
    let old: Vec<LogEntry> = (1..=5).map(|i| e(i, 100)).collect();
    s.append_raft(stale, &old, None, Durability::Strict).expect("append_raft succeeds");
    let new = LogEntry { term: 2, ..e(3, 50) };
    s.append_raft(stale, &[new], None, Durability::Strict).expect("append_raft succeeds");
    settle(&mut s, &mut disk, &mut now);
    let mut most = 0;
    // 7 MiB of entries of the busy group, with a snapshot every 120 KiB.
    for round in 1..=600u64 {
        s.append_raft(busy, &[e(round, 12_000)], None, Durability::Strict)
            .expect("append_raft succeeds");
        if round % 10 == 0 {
            s.save_snapshot(busy, snap(round), Bytes::from("x")).expect("save_snapshot succeeds");
        }
        settle(&mut s, &mut disk, &mut now);
        most = most.max(wal_segments(&mut disk));
    }
    let held = wal_segments(&mut disk);
    assert!(most <= 4, "the WAL reached {most} segments (now {held}, {:?})", s.wal_disk_bytes());
    // Each time the WAL filled a few segments the two tails went again: a few hundred bytes.
    let carried = s.metrics().carried_tails;
    assert!((2..=2 * 8).contains(&carried), "{carried} tails written again");
    // After a restart each group has what it had.
    let s = recover(&cfg, &mut disk);
    let q = s.group(quiet).expect("the quiet group");
    assert_eq!((q.snapshot_index, q.last_index(), q.last_truncate), (1, 3, 0));
    let got = s.entries(quiet, 2, 4, u64::MAX).expect("entries succeeds");
    assert_eq!(
        got.iter().map(|x| x.data.clone()).collect::<Vec<_>>(),
        [e(2, 100).data, e(3, 100).data]
    );
    let st = s.group(stale).expect("the stale group");
    assert_eq!((st.last_index(), st.term(3), st.last_truncate), (3, Some(2), 3));
    assert_eq!(s.group(busy).expect("the busy group").last_index(), 600);
}

#[test]
fn release_floor_holds_back_the_wal() {
    // The segments fill by the bytes written in clear.
    let cfg = StorageConfig { compress_wal: false, ..small_cfg() };
    let mut disk = MemDisk::new();
    let mut s = recover(&cfg, &mut disk);
    let mut now = Nanos::ZERO;
    let g = GroupId(1);
    s.create_group(g, Bytes::new(), Durability::Strict).expect("create_group succeeds");
    // The LSM still needs everything: snapshots would compact what it has not flushed.
    s.set_release_floor(g, ReleaseProvider::Lsm, Some(0));
    for round in 1..=200u64 {
        s.append_raft(g, &[e(round, 40_000)], None, Durability::Strict)
            .expect("append_raft succeeds");
        if round % 20 == 0 {
            let refused = s.save_snapshot(g, snap(round), Bytes::new());
            assert!(matches!(refused, Err(StorageError::Invalid(_))), "{refused:?}");
        }
        settle(&mut s, &mut disk, &mut now);
    }
    let held = wal_segments(&mut disk);
    assert!(held > 4, "the floor retains the WAL ({held} segments)");
    // The store says what the WAL takes and who holds its oldest segment back.
    assert_eq!(s.wal_disk_bytes(), held as u64 * cfg.wal_segment_size);
    assert!(s.entries_bytes() >= 200 * 40_000);
    let holder =
        teseladb_raftlog::WalHolder { group: g, behind_snapshot: true, behind_floor: true };
    assert_eq!(s.wal_holders(), vec![holder]);
    assert_eq!(
        s.entries(g, 1, 2, u64::MAX).expect("entries succeeds")[0].index,
        1,
        "every entry is still there"
    );
    // A second provider further back keeps holding it; the lowest floor counts.
    s.set_release_floor(g, ReleaseProvider::Search, Some(10));
    s.set_release_floor(g, ReleaseProvider::Lsm, Some(200));
    assert_eq!(s.release_floor_of(g), Some(10));
    assert!(s.save_snapshot(g, snap(150), Bytes::new()).is_err());
    s.save_snapshot(g, snap(10), Bytes::new()).expect("save_snapshot succeeds");
    settle(&mut s, &mut disk, &mut now);
    assert!(wal_segments(&mut disk) >= held - 1, "still held by search");
    // Once it holds nothing back, only the snapshot counts.
    s.set_release_floor(g, ReleaseProvider::Search, None);
    assert_eq!(s.release_floor_of(g), Some(200));
    s.append_raft(g, &[e(201, 10)], None, Durability::Strict).expect("append_raft succeeds");
    s.save_snapshot(g, snap(200), Bytes::new()).expect("save_snapshot succeeds");
    settle(&mut s, &mut disk, &mut now);
    s.append_raft(g, &[e(202, 10)], None, Durability::Strict).expect("append_raft succeeds");
    settle(&mut s, &mut disk, &mut now);
    assert!(wal_segments(&mut disk) <= 2, "{}", wal_segments(&mut disk));
    assert!(s.wal_holders().iter().all(|h| !h.behind_floor));
    assert!(s.entries_bytes() < 40_000);
}

#[test]
fn the_store_names_the_groups_that_hold_the_most_of_its_log_in_memory() {
    let cfg = small_cfg();
    let mut disk = MemDisk::new();
    let mut s = recover(&cfg, &mut disk);
    let mut now = Nanos::ZERO;
    let (small, large, empty) = (GroupId(1), GroupId(2), GroupId(3));
    for g in [small, large, empty] {
        s.create_group(g, Bytes::new(), Durability::Strict).expect("create_group succeeds");
    }
    for round in 1..=10u64 {
        s.append_raft(small, &[e(round, 1_000)], None, Durability::Strict)
            .expect("append_raft succeeds");
        s.append_raft(large, &[e(round, 30_000)], None, Durability::Strict)
            .expect("append_raft succeeds");
        settle(&mut s, &mut disk, &mut now);
    }
    assert_eq!(s.entries_bytes(), 310_000);
    // Everything fits: nobody to name. Past what fits, the largest first, and only as many
    // as it takes; a group without entries is never named.
    assert_eq!(s.memory_holders(310_000), Vec::<GroupId>::new());
    assert_eq!(s.memory_holders(100_000), vec![large]);
    assert_eq!(s.memory_holders(5_000), vec![large, small]);
    assert_eq!(s.memory_holders(0), vec![large, small]);
    // A snapshot lets the entries of the group it covers go, with its segment still there.
    s.save_snapshot(large, snap(10), Bytes::new()).expect("save_snapshot succeeds");
    settle(&mut s, &mut disk, &mut now);
    assert_eq!(s.entries_bytes(), 10_000);
    assert_eq!(s.memory_holders(5_000), vec![small]);
}

#[test]
fn crash_during_snapshot_write_keeps_old_or_new_complete() {
    let cfg: StorageConfig = small_cfg();
    for seed in 0..200 {
        let mut disk =
            SimDisk::new(SimDiskConfig { torn_write_probability: 0.7, ..Default::default() });
        let mut rng = Rng::new(seed);
        let mut s = CoreStore::recover(&cfg, 0, &mut disk).expect("recover succeeds").0;
        let mut now = Nanos::ZERO;
        let g = GroupId(1);
        s.create_group(g, Bytes::new(), Durability::Strict).expect("create_group succeeds");
        s.append_raft(g, &(1..=4).map(|i| e(i, 100)).collect::<Vec<_>>(), None, Durability::Strict)
            .expect("append_raft succeeds");
        s.save_snapshot(g, snap(2), Bytes::from_vec(vec![2; 9000]))
            .expect("save_snapshot succeeds");
        settle(&mut s, &mut disk, &mut now);
        s.save_snapshot(g, snap(4), Bytes::from_vec(vec![4; 9000]))
            .expect("save_snapshot succeeds");
        let stop = rng.range(0, 8);
        for _ in 0..stop {
            match s.poll_io(now) {
                Some(op) => {
                    let d = disk.execute(op);
                    s.on_io_done(d, now);
                }
                None => break,
            }
        }
        disk.crash(&mut rng);
        let mut s2 = CoreStore::recover(&cfg, 0, &mut disk)
            .unwrap_or_else(|e| panic!("seed {seed}: {e:?}"))
            .0;
        let (meta, tok) = s2.load_snapshot(g).expect("load_snapshot succeeds");
        let c = s2.run_io(&mut disk, now);
        let (got_meta, data) = c.snapshots[0].1.clone().expect("clone succeeds");
        assert_eq!(got_meta.index, meta.index);
        let expected = vec![meta.index.to_le_bytes()[0]; 9000];
        assert!(meta.index == 2 || meta.index == 4);
        assert_eq!(data.to_vec(), expected, "seed {seed}");
        let _ = tok;
    }
}
