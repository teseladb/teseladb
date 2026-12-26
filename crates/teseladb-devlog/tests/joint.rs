//! The parts of a joint commit in the device log (012 FR-047, 033 FR-022): the writes of several cores that carry a part of
//! the same commit go in one record, so a crash leaves all of them or none. What a core asks after a write of its own that
//! waits goes behind it, and the other cores go on.

use std::collections::BTreeMap;

use teseladb_devlog::port::LogReq;
use teseladb_devlog::state::{Answers, LogState};
use teseladb_raftlog::{
    Disk, FileId, IoDone, IoErrno, IoOp, MemDisk, Part, SimDisk, SimDiskConfig,
};
use teseladb_types::{Bytes, Rng};

const FILE_BYTES: u64 = 1 << 20;

fn part(joint: u128, of: u16) -> Part {
    Part { joint, of }
}

fn sync_op(batch: u64) -> IoOp {
    IoOp::Sync { file: FileId(1), batch }
}

/// `len` bytes that start from `seed` and have no run long enough for a `FILL`.
fn pattern(seed: u8, len: usize) -> Vec<u8> {
    (0..len).map(|i| ((i * 7 + usize::from(seed)) % 251) as u8).collect()
}

fn write(s: &mut LogState, core: u16, offset: u64, data: &[u8], parts: &[Part]) {
    let data = Bytes::copy_from_slice(data);
    LogReq::Write { wal: 1, offset, data, parts: parts.to_vec() }.apply(s, core);
}

fn sync(s: &mut LogState, core: u16, batch: u64) {
    LogReq::Sync(sync_op(batch)).apply(s, core);
}

/// The syncs answered, each with its core and its number.
fn synced(answers: &Answers) -> Vec<(u16, u64)> {
    answers
        .iter()
        .map(|(core, done)| match done {
            IoDone::Ok(IoOp::Sync { batch, .. }) => (*core, *batch),
            other => panic!("core {core}: {other:?}"),
        })
        .collect()
}

/// A log with an empty segment 1 of each of `cores` cores, durable.
fn log(disk: &mut dyn Disk, cores: u16) -> LogState {
    let mut s = LogState::recover(disk, FILE_BYTES).unwrap();
    for core in 0..cores {
        LogReq::Create { wal: 1, len: 0 }.apply(&mut s, core);
        sync(&mut s, core, 0);
    }
    assert_eq!(s.flush(disk).len(), usize::from(cores));
    s
}

/// What a log that starts from `disk` now finds in segment 1 of `core`.
fn found(disk: &MemDisk, core: u16) -> Vec<u8> {
    let mut disk = disk.clone();
    let mut again = LogState::recover(&mut disk, FILE_BYTES).unwrap();
    again.read(&mut disk, core, 1).unwrap()
}

#[test]
fn the_parts_of_a_commit_go_in_one_record() {
    let mut disk = MemDisk::new();
    let mut s = log(&mut disk, 2);
    let before = s.stats().records;
    write(&mut s, 0, 0, &pattern(1, 300), &[part(7, 2)]);
    sync(&mut s, 0, 1);
    assert!(s.flush(&mut disk).is_empty(), "the other part has not come");
    assert_eq!(s.stats().records, before);
    assert_eq!(found(&disk, 0), []);
    write(&mut s, 1, 0, &pattern(2, 300), &[part(7, 2)]);
    sync(&mut s, 1, 1);
    let mut answers = synced(&s.flush(&mut disk));
    answers.sort_unstable();
    assert_eq!(answers, [(0, 1), (1, 1)]);
    assert_eq!(s.stats().records, before + 1);
    assert_eq!(found(&disk, 0), pattern(1, 300));
    assert_eq!(found(&disk, 1), pattern(2, 300));
}

#[test]
fn a_write_with_every_part_of_its_commits_waits_for_nobody() {
    let mut disk = MemDisk::new();
    let mut s = log(&mut disk, 1);
    write(&mut s, 0, 0, &pattern(1, 300), &[part(7, 2), part(8, 1), part(7, 2)]);
    sync(&mut s, 0, 1);
    assert_eq!(synced(&s.flush(&mut disk)), [(0, 1)]);
    assert_eq!(s.held_cores().count(), 0);
}

#[test]
fn the_parts_of_a_core_may_come_in_two_writes() {
    let mut disk = MemDisk::new();
    let mut s = log(&mut disk, 1);
    write(&mut s, 0, 0, &pattern(1, 300), &[part(7, 2)]);
    sync(&mut s, 0, 1);
    assert!(s.flush(&mut disk).is_empty());
    let before = s.stats().records;
    write(&mut s, 0, 300, &pattern(2, 300), &[part(7, 2)]);
    sync(&mut s, 0, 2);
    assert_eq!(synced(&s.flush(&mut disk)), [(0, 1), (0, 2)]);
    assert_eq!(s.stats().records, before + 1);
}

#[test]
fn what_a_core_asks_after_its_part_waits_and_the_others_go_on() {
    let mut disk = MemDisk::new();
    let mut s = log(&mut disk, 3);
    write(&mut s, 0, 0, &pattern(1, 100), &[]);
    sync(&mut s, 0, 1);
    write(&mut s, 0, 100, &pattern(2, 100), &[part(7, 2)]);
    sync(&mut s, 0, 2);
    write(&mut s, 0, 200, &pattern(3, 100), &[]);
    sync(&mut s, 0, 3);
    write(&mut s, 2, 0, &pattern(4, 100), &[]);
    sync(&mut s, 2, 1);
    assert_eq!(s.held_cores().collect::<Vec<_>>(), [0]);
    assert_eq!(synced(&s.flush(&mut disk)), [(0, 1), (2, 1)], "what came before the part goes");
    assert_eq!(found(&disk, 0), pattern(1, 100));
    write(&mut s, 1, 0, &pattern(5, 100), &[part(7, 2)]);
    sync(&mut s, 1, 1);
    let mut answers = synced(&s.flush(&mut disk));
    answers.sort_unstable();
    assert_eq!(answers, [(0, 2), (0, 3), (1, 1)]);
    let whole = [pattern(1, 100), pattern(2, 100), pattern(3, 100)].concat();
    assert_eq!(found(&disk, 0), whole);
    assert_eq!(s.held_cores().count(), 0);
}

#[test]
fn commits_that_cross_go_together() {
    let mut disk = MemDisk::new();
    let mut s = log(&mut disk, 2);
    let before = s.stats().records;
    write(&mut s, 0, 0, &pattern(1, 100), &[part(7, 2)]);
    write(&mut s, 1, 0, &pattern(2, 100), &[part(8, 2)]);
    write(&mut s, 0, 100, &pattern(3, 100), &[part(8, 2)]);
    sync(&mut s, 0, 1);
    assert!(
        s.flush(&mut disk).is_empty(),
        "the second commit is whole, and is behind one that is not"
    );
    write(&mut s, 1, 100, &pattern(4, 100), &[part(7, 2)]);
    sync(&mut s, 1, 1);
    assert_eq!(s.flush(&mut disk).len(), 2);
    assert_eq!(s.stats().records, before + 1);
    assert_eq!(found(&disk, 0), [pattern(1, 100), pattern(3, 100)].concat());
    assert_eq!(found(&disk, 1), [pattern(2, 100), pattern(4, 100)].concat());
}

#[test]
fn a_commit_behind_one_that_is_not_whole_keeps_its_other_parts_back() {
    let mut disk = MemDisk::new();
    let mut s = log(&mut disk, 3);
    // Commit 8 is whole, but its part in core 0 is behind one of commit 7, whose other part is to come from core 2.
    write(&mut s, 0, 0, &pattern(1, 100), &[part(7, 2)]);
    write(&mut s, 0, 100, &pattern(2, 100), &[part(8, 2)]);
    write(&mut s, 1, 0, &pattern(3, 100), &[part(8, 2)]);
    sync(&mut s, 1, 1);
    assert!(s.flush(&mut disk).is_empty());
    // Commit 9 comes behind it in core 1 and is whole too: core 2 waits with it.
    write(&mut s, 1, 100, &pattern(4, 100), &[part(9, 2)]);
    write(&mut s, 2, 0, &pattern(5, 100), &[part(9, 2)]);
    sync(&mut s, 2, 1);
    assert!(s.flush(&mut disk).is_empty());
    assert_eq!(s.held_cores().collect::<Vec<_>>(), [0, 1, 2]);
    let before = s.stats().records;
    write(&mut s, 2, 100, &pattern(6, 100), &[part(7, 2)]);
    assert_eq!(s.flush(&mut disk).len(), 2);
    assert_eq!(s.stats().records, before + 1);
    assert_eq!(found(&disk, 0), [pattern(1, 100), pattern(2, 100)].concat());
    assert_eq!(found(&disk, 1), [pattern(3, 100), pattern(4, 100)].concat());
    assert_eq!(found(&disk, 2), [pattern(5, 100), pattern(6, 100)].concat());
}

#[test]
fn what_is_whole_goes_though_a_later_part_waits() {
    let mut disk = MemDisk::new();
    let mut s = log(&mut disk, 3);
    write(&mut s, 0, 0, &pattern(1, 100), &[part(7, 2)]);
    sync(&mut s, 0, 1);
    write(&mut s, 0, 100, &pattern(2, 100), &[part(8, 2)]);
    sync(&mut s, 0, 2);
    write(&mut s, 1, 0, &pattern(3, 100), &[part(7, 2)]);
    sync(&mut s, 1, 1);
    assert_eq!(synced(&s.flush(&mut disk)), [(0, 1), (1, 1)]);
    assert_eq!(s.held_cores().collect::<Vec<_>>(), [0]);
    assert_eq!(found(&disk, 0), pattern(1, 100));
    write(&mut s, 2, 0, &pattern(4, 100), &[part(8, 2)]);
    assert_eq!(synced(&s.flush(&mut disk)), [(0, 2)]);
}

#[test]
fn a_read_sees_what_the_log_holds_back() {
    let mut disk = MemDisk::new();
    let mut s = log(&mut disk, 1);
    write(&mut s, 0, 0, &pattern(1, 100), &[]);
    write(&mut s, 0, 100, &pattern(2, 100), &[part(7, 2)]);
    assert_eq!(s.read(&mut disk, 0, 1).unwrap(), [pattern(1, 100), pattern(2, 100)].concat());
    LogReq::Truncate { wal: 1, len: 150 }.apply(&mut s, 0);
    let cut = [pattern(1, 100), pattern(2, 100)[..50].to_vec()].concat();
    assert_eq!(s.read(&mut disk, 0, 1).unwrap(), cut);
    // A segment that is only in what waits, and one that it removes.
    LogReq::Create { wal: 2, len: 64 }.apply(&mut s, 0);
    let data = Bytes::copy_from_slice(b"held");
    LogReq::Write { wal: 2, offset: 10, data, parts: Vec::new() }.apply(&mut s, 0);
    let mut second = vec![0; 64];
    second[10..14].copy_from_slice(b"held");
    assert_eq!(s.read(&mut disk, 0, 2).unwrap(), second);
    LogReq::Remove { wal: 1 }.apply(&mut s, 0);
    assert_eq!(s.read(&mut disk, 0, 1), Err(IoErrno::NotFound));
    assert_eq!(s.read(&mut disk, 0, 3), Err(IoErrno::NotFound));
    assert_eq!(s.held_cores().count(), 1, "a read lets nothing go");
}

/// A disk whose syncs fail once `broken`.
struct Broken {
    disk: MemDisk,
    broken: bool,
}

impl Disk for Broken {
    fn list(&mut self, dir: &std::path::Path) -> Result<Vec<std::path::PathBuf>, IoErrno> {
        self.disk.list(dir)
    }

    fn read_all(&mut self, path: &std::path::Path) -> Result<Vec<u8>, IoErrno> {
        self.disk.read_all(path)
    }

    fn execute(&mut self, op: IoOp) -> IoDone {
        if self.broken && matches!(op, IoOp::Sync { .. }) {
            return IoDone::Err { op, errno: IoErrno::Io };
        }
        self.disk.execute(op)
    }
}

#[test]
fn a_log_that_fails_answers_what_it_held_back() {
    let mut disk = Broken { disk: MemDisk::new(), broken: false };
    let mut s = log(&mut disk, 2);
    write(&mut s, 0, 0, &pattern(1, 100), &[part(7, 2)]);
    sync(&mut s, 0, 1);
    write(&mut s, 1, 0, &pattern(2, 100), &[]);
    sync(&mut s, 1, 1);
    disk.broken = true;
    let mut failed: Vec<u16> = s
        .flush(&mut disk)
        .iter()
        .map(|(core, done)| {
            assert!(matches!(done, IoDone::Err { .. }), "{done:?}");
            *core
        })
        .collect();
    failed.sort_unstable();
    assert_eq!(failed, [0, 1]);
    assert_eq!(s.held_cores().count(), 0);
    // Nothing waits any more for what will not come.
    write(&mut s, 0, 100, &pattern(3, 100), &[part(8, 2)]);
    sync(&mut s, 0, 2);
    assert_eq!(s.flush(&mut disk).len(), 1);
}

/// What a core hands the log: bytes at the end of its segment with their parts, and then a sync, or not.
struct Turn {
    core: u16,
    data: Vec<u8>,
    parts: Vec<Part>,
    syncs: bool,
}

/// The turns of three cores: writes on their own, and those of `commits` commits of one to three parts, which each core
/// hands in an order of its own.
fn turns(rng: &mut Rng, commits: u128) -> Vec<Turn> {
    let mut queues: Vec<Vec<Vec<Part>>> = vec![Vec::new(); 3];
    for joint in 1..=commits {
        let first = rng.range(0, 3) as usize;
        let of = rng.range(1, 4) as u16;
        for k in 0..usize::from(of) {
            let queue = &mut queues[(first + k * rng.range(1, 3) as usize) % 3];
            match queue.last_mut() {
                Some(last) if rng.range(0, 3) == 0 => last.push(part(joint, of)),
                _ => queue.push(vec![part(joint, of)]),
            }
            if rng.range(0, 3) == 0 {
                queue.push(Vec::new());
            }
        }
    }
    let mut next = [0usize; 3];
    let mut turns = Vec::new();
    while (0..3).any(|c| next[c] < queues[c].len()) {
        let core = rng.range(0, 3) as usize;
        let Some(parts) = queues[core].get(next[core]) else { continue };
        next[core] += 1;
        let mut data = vec![0u8; rng.range(1, 900) as usize];
        rng.fill(&mut data);
        let syncs = rng.range(0, 2) == 0;
        turns.push(Turn { core: core as u16, data, parts: parts.clone(), syncs });
    }
    turns
}

/// Whether turn `i` of `turns` asks for a sync: the last one of each core does, so that everything ends durable.
fn syncs(turns: &[Turn], i: usize) -> bool {
    turns[i].syncs || !turns[i + 1..].iter().any(|t| t.core == turns[i].core)
}

/// What a run left: its disk, the last turn of each core whose sync was answered, and the operations that its disk did.
struct Left {
    disk: SimDisk,
    answered: BTreeMap<u16, u64>,
    used: usize,
}

/// Runs `turns` on a log over a disk that stops after `most` operations.
fn run(turns: &[Turn], most: usize, seed: u64) -> Left {
    let cfg = SimDiskConfig { torn_write_probability: 0.5, ..SimDiskConfig::default() };
    let mut disk = SimDisk::new(cfg);
    let mut s = log(&mut disk, 3);
    let mut rng = Rng::new(seed);
    let mut offsets = [0u64; 3];
    let mut answered = BTreeMap::new();
    let mut used = 0;
    let mut ops: Vec<IoOp> = Vec::new();
    let mut in_flight: Vec<IoOp> = Vec::new();
    let mut i = 0;
    loop {
        if let Some(t) = turns.get(i) {
            let at = &mut offsets[usize::from(t.core)];
            write(&mut s, t.core, *at, &t.data, &t.parts);
            *at += t.data.len() as u64;
            if syncs(turns, i) {
                sync(&mut s, t.core, i as u64);
            }
            i += 1;
        }
        let mut answers = s.next(&mut disk, &mut ops);
        in_flight.append(&mut ops);
        // The disk ends some of what it has, in the order that it was handed out.
        let some = rng.range(0, in_flight.len() as u64 + 1) as usize;
        let n = if i < turns.len() { some } else { in_flight.len() };
        for op in in_flight.drain(..n) {
            if used == most {
                return Left { disk, answered, used };
            }
            used += 1;
            answers.extend(s.on_done(&disk.execute(op)));
        }
        for (core, batch) in synced(&answers) {
            let last = answered.entry(core).or_insert(0);
            *last = batch.max(*last);
        }
        if i == turns.len() && in_flight.is_empty() && !s.has_waiting() && !s.syncing() {
            assert_eq!(s.held_cores().count(), 0, "every part came");
            return Left { disk, answered, used };
        }
    }
}

#[test]
fn a_crash_at_any_operation_leaves_all_the_parts_of_a_commit_or_none() {
    for seed in 0..40u64 {
        let turns = turns(&mut Rng::new(seed), 14);
        let whole = run(&turns, usize::MAX, seed);
        for core in 0..3u16 {
            let last = turns.iter().rposition(|t| t.core == core).map(|i| i as u64);
            assert_eq!(whole.answered.get(&core).copied(), last, "seed {seed} core {core}");
        }
        for most in 0..=whole.used {
            let mut left = run(&turns, most, seed);
            left.disk.crash(&mut Rng::new(seed ^ most as u64));
            let mut again = LogState::recover(&mut left.disk, FILE_BYTES).unwrap();
            // How many parts of each commit are there: the bytes of a core are those of its first turns.
            let mut kept: BTreeMap<u128, (u16, u16)> = BTreeMap::new();
            for core in 0..3u16 {
                let got = again.read(&mut left.disk, core, 1).unwrap();
                let mut at = 0;
                for (i, t) in turns.iter().enumerate().filter(|(_, t)| t.core == core) {
                    let there = got.get(at..at + t.data.len()) == Some(&t.data[..]);
                    assert!(there || at == got.len(), "seed {seed} most {most} core {core}: torn");
                    let durable = left.answered.get(&core).is_some_and(|last| i as u64 <= *last);
                    assert!(
                        there || !durable,
                        "seed {seed} most {most} core {core}: lost turn {i}"
                    );
                    if there {
                        at += t.data.len();
                        for p in &t.parts {
                            kept.entry(p.joint).or_insert((0, p.of)).0 += 1;
                        }
                    }
                }
            }
            for (joint, (there, of)) in kept {
                assert_eq!(there, of, "seed {seed} most {most}: commit {joint} is half there");
            }
        }
    }
}
