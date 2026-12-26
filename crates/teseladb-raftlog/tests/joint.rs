//! The parts of joint commits in the log of a core (012 FR-047): the write of a batch says which ones its entries are, and the
//! batch goes out with no sync of those before it done, because what they wait for may be the parts that it has.

mod common;

use common::*;
use teseladb_raftlog::format::wal::EntryKind;
use teseladb_raftlog::{
    CoreStore, Disk, HardState, IoDone, IoErrno, IoOp, LogEntry, MemDisk, Part, StorageConfig,
    StorageError, Ticket,
};
use teseladb_types::{Bytes, Durability, GroupId, Nanos};

const G: GroupId = GroupId(1);
const H: GroupId = GroupId(2);

fn part(joint: u128, of: u16) -> Part {
    Part { joint, of }
}

fn entry(index: u64, len: usize) -> LogEntry {
    LogEntry { index, term: 1, kind: EntryKind::Normal, data: Bytes::from_vec(vec![7; len]) }
}

fn pipelined(depth: usize) -> StorageConfig {
    // The batches are counted against the segment's size as they are written: in clear.
    StorageConfig { max_inflight_batches: depth, compress_wal: false, ..small_cfg() }
}

/// A store with groups `G` and `H` created and on disk.
fn ready(cfg: &StorageConfig, disk: &mut MemDisk) -> CoreStore {
    let mut s = recover(cfg, disk);
    for g in [G, H] {
        s.create_group(g, Bytes::new(), Durability::Strict).expect("create_group succeeds");
    }
    settle(&mut s, disk, &mut Nanos::ZERO.clone());
    s
}

fn append(s: &mut CoreStore, index: u64, len: usize) -> Ticket {
    s.append_raft(G, &[entry(index, len)], None, Durability::Strict).expect("append_raft succeeds")
}

fn append_joint(s: &mut CoreStore, g: GroupId, index: u64, len: usize, parts: &[Part]) -> Ticket {
    s.append_joint(g, &[entry(index, len)], None, parts).expect("append_joint succeeds")
}

/// What a store gave until it gave nothing more, with every sync kept without being done.
#[derive(Default)]
struct Out {
    /// The parts that each write of a batch says.
    writes: Vec<Vec<Part>>,
    syncs: Vec<IoOp>,
    acked: Vec<Ticket>,
}

/// Runs what `s` gives at `now`, but its syncs.
fn but_syncs(s: &mut CoreStore, disk: &mut MemDisk, now: Nanos) -> Out {
    let mut out = Out::default();
    while let Some(op) = s.poll_io(now) {
        match &op {
            IoOp::Sync { .. } | IoOp::SyncDir { .. } => {
                out.syncs.push(op);
                continue;
            }
            // The header of a segment is no batch's.
            IoOp::WriteAt { offset, .. } if *offset > 0 => out.writes.push(Vec::new()),
            IoOp::WriteJoint { parts, .. } => out.writes.push(parts.clone()),
            _ => {}
        }
        out.acked.extend(ok_tickets(&s.on_io_done(disk.execute(op), now)));
    }
    out
}

/// Does `syncs` in order. Returns the tickets that they acknowledge.
fn sync(s: &mut CoreStore, disk: &mut MemDisk, syncs: Vec<IoOp>) -> Vec<Ticket> {
    let done = |op| ok_tickets(&s.on_io_done(disk.execute(op), Nanos::ZERO));
    syncs.into_iter().flat_map(done).collect()
}

#[test]
fn the_write_of_a_batch_says_which_parts_it_has() {
    let mut disk = MemDisk::new();
    let mut s = ready(&pipelined(4), &mut disk);
    append(&mut s, 1, 100);
    let a = append_joint(&mut s, G, 2, 100, &[part(7, 3), part(8, 2)]);
    let b = append_joint(&mut s, H, 1, 100, &[part(7, 3)]);
    let out = but_syncs(&mut s, &mut disk, Nanos::ZERO);
    assert_eq!(out.writes, [vec![part(7, 3), part(8, 2), part(7, 3)]]);
    assert_eq!(sync(&mut s, &mut disk, out.syncs)[1..], [a, b]);
    append(&mut s, 3, 100);
    assert_eq!(but_syncs(&mut s, &mut disk, Nanos::ZERO).writes, [vec![]]);
}

#[test]
fn a_part_goes_with_its_entry_though_the_hard_state_goes_in_another_batch() {
    let cfg = pipelined(4);
    let mut disk = MemDisk::new();
    let mut s = ready(&cfg, &mut disk);
    let hs = HardState { term: 1, vote: 1, commit: 0 };
    let whole = usize::try_from(cfg.max_batch_bytes).expect("a small batch");
    s.append_joint(G, &[entry(1, whole)], Some(hs), &[part(7, 2)]).expect("append_joint succeeds");
    let out = but_syncs(&mut s, &mut disk, Nanos::ZERO);
    assert_eq!(out.writes, [vec![part(7, 2)], vec![]]);
}

#[test]
fn a_batch_with_a_part_and_those_before_it_go_past_the_most_in_flight() {
    let cfg = pipelined(2);
    let whole = usize::try_from(cfg.max_batch_bytes).expect("a small batch");
    let mut disk = MemDisk::new();
    let mut s = ready(&cfg, &mut disk);
    let mut tickets = Vec::new();
    let mut syncs = Vec::new();
    for index in 1..=2 {
        tickets.push(append(&mut s, index, 100));
        syncs.extend(but_syncs(&mut s, &mut disk, Nanos::ZERO).syncs);
    }
    tickets.push(append(&mut s, 3, whole));
    assert!(s.poll_io(Nanos::ZERO).is_none(), "two batches in flight, no more");
    // It takes a batch of its own, after the one that waits.
    tickets.push(append_joint(&mut s, G, 4, 100, &[part(7, 2)]));
    let out = but_syncs(&mut s, &mut disk, Nanos::ZERO);
    assert_eq!(out.writes, [vec![], vec![part(7, 2)]]);
    syncs.extend(out.syncs);
    // Those after it wait as ever.
    tickets.push(append(&mut s, 5, 100));
    assert!(s.poll_io(Nanos::ZERO).is_none(), "four batches in flight");
    assert_eq!(sync(&mut s, &mut disk, syncs), tickets[..4]);
    let out = but_syncs(&mut s, &mut disk, Nanos::ZERO);
    assert_eq!(out.writes, [vec![]]);
    assert_eq!(sync(&mut s, &mut disk, out.syncs), tickets[4..]);
}

#[test]
fn a_batch_with_a_part_waits_for_no_sync_of_a_segment_or_of_its_directory() {
    let cfg = pipelined(2);
    let mut disk = MemDisk::new();
    let mut s = ready(&cfg, &mut disk);
    let (mut tickets, mut syncs) = (Vec::new(), Vec::new());
    // Batches of some 32 KB: they fill two segments of 1 MB and open the third.
    let last = 70;
    for index in 1..=last {
        let of = part(u128::from(index), 2);
        tickets.push(append_joint(&mut s, G, index, 30_000, &[of]));
        let out = but_syncs(&mut s, &mut disk, Nanos::ZERO);
        assert_eq!(out.writes, [vec![of]], "batch {index} goes at once");
        assert_eq!(out.acked, []);
        syncs.extend(out.syncs);
    }
    let dirs = syncs.iter().filter(|op| matches!(op, IoOp::SyncDir { .. })).count();
    assert_eq!(dirs, 2, "two batches open a segment whose directory is not synced");
    assert_eq!(sync(&mut s, &mut disk, syncs), tickets);
    settle(&mut s, &mut disk, &mut Nanos::ZERO.clone());
    assert!(s.writes_settled());
    let again = recover(&cfg, &mut disk);
    assert_eq!(again.group(G).map(teseladb_raftlog::GroupLog::last_index), Some(last));
}

#[test]
fn a_full_disk_takes_a_part_and_writes_it_once_it_has_room() {
    let mut disk = MemDisk::new();
    let mut s = recover(&pipelined(4), &mut disk);
    disk.inject_error("create", IoErrno::NoSpace);
    let made = s.create_group(G, Bytes::new(), Durability::Strict).expect("create_group succeeds");
    assert_eq!(but_syncs(&mut s, &mut disk, Nanos::ZERO).writes, Vec::<Vec<Part>>::new());
    assert!(s.is_disk_full());
    let refused = s.append_raft(G, &[entry(1, 100)], None, Durability::Strict);
    assert_eq!(refused, Err(StorageError::DiskFull));
    // The other parts of its commit may be written already: this one cannot be refused.
    let taken = append_joint(&mut s, G, 1, 100, &[part(7, 2)]);
    assert!(s.poll_io(Nanos::ZERO).is_none(), "it tries again in a while");
    let out = but_syncs(&mut s, &mut disk, Nanos::from_secs(1));
    assert_eq!(out.writes, [vec![], vec![part(7, 2)]]);
    assert_eq!(sync(&mut s, &mut disk, out.syncs), [made, taken]);
}

#[test]
fn a_store_that_stopped_takes_no_part() {
    let mut disk = MemDisk::new();
    let mut s = ready(&pipelined(4), &mut disk);
    append(&mut s, 1, 100);
    let out = but_syncs(&mut s, &mut disk, Nanos::ZERO);
    let failed = IoDone::Err { op: out.syncs[0].without_data(), errno: IoErrno::Io };
    s.on_io_done(failed, Nanos::ZERO);
    assert!(s.is_failed());
    let refused = s.append_joint(G, &[entry(2, 100)], None, &[part(7, 2)]);
    assert_eq!(refused, Err(StorageError::CoreFailed));
}
