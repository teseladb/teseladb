//! Background work in steps (004 FR-030, T050): a flush and a compaction take 64 KiB of entries
//! at a time and yield between two steps, and what they write is what they wrote in one go.
//!
//! And that work left for later while its core has messages to take (012 FR-030): an LSM told
//! to hold it hands out no operation of a flush, says it left one, goes on once it is told to
//! hold no more, and does not hold what already slows its writers.

mod common;

use std::path::Path;

use common::{open, small, ts};
use teseladb_lsm::{Lsm, LsmConfig, Polled};
use teseladb_raftlog::{Disk, IoOp, MemDisk};
use teseladb_types::{GroupId, Nanos};

const G: GroupId = GroupId(1);
const NOW: Nanos = Nanos::ZERO;

/// Memtables of 512 KiB: a flush has several steps of 64 KiB.
fn cfg() -> LsmConfig {
    LsmConfig { memtable_bytes: 512 << 10, ..small() }
}

/// Runs the LSM's disk operations until none is left, a step of background work at a time:
/// how many times it yielded.
fn run_in_steps(lsm: &mut Lsm, disk: &mut MemDisk) -> usize {
    let mut yields = 0;
    loop {
        match lsm.poll_io_step(NOW) {
            Polled::Op(op) => {
                let done = disk.execute(op);
                lsm.on_io_done(done, NOW);
            }
            Polled::More => yields += 1,
            Polled::Idle => return yields,
        }
    }
}

/// Writes `n` documents of 1 KiB in an order of its own, running the I/O after each with
/// `run`, then flushes and compacts everything.
fn fill(lsm: &mut Lsm, disk: &mut MemDisk, n: u64, mut run: impl FnMut(&mut Lsm, &mut MemDisk)) {
    for i in 1..=n {
        let key = format!("k{:06}", i * 7919 % n);
        lsm.put(G, i, key.as_bytes(), ts(i, 0), &[b'v'; 1024]).unwrap();
        run(lsm, disk);
    }
    lsm.flush();
    run(lsm, disk);
    lsm.compact_all();
    run(lsm, disk);
}

#[test]
fn a_flush_and_a_compaction_yield_between_steps_and_write_the_same_files() {
    let cfg = cfg();
    let (mut whole, mut stepped) = (MemDisk::new(), MemDisk::new());
    let mut a = open(&cfg, &mut whole);
    fill(&mut a, &mut whole, 3_000, |l, d| drop(l.run_io(d, NOW)));
    let mut b = open(&cfg, &mut stepped);
    let mut yields = 0;
    fill(&mut b, &mut stepped, 3_000, |l, d| yields += run_in_steps(l, d));
    // Three megabytes flushed and then compacted, 64 KiB at a time: a step that ends its file
    // or needs a block from the disk hands out an operation and does not count here.
    assert!(yields >= 30, "{yields} yields");
    let dir = Path::new("core-00/lsm");
    let (mut names, mut other) = (whole.list(dir).unwrap(), stepped.list(dir).unwrap());
    names.sort();
    other.sort();
    assert_eq!(names, other);
    for name in names {
        let (one, two) = (whole.read_all(&name).unwrap(), stepped.read_all(&name).unwrap());
        assert!(one == two, "{name:?} differs");
    }
}

#[test]
fn a_flush_takes_its_memtable_a_step_at_a_time() {
    let cfg = cfg();
    let mut disk = MemDisk::new();
    let mut lsm = open(&cfg, &mut disk);
    for i in 1..=400u64 {
        lsm.put(G, i, format!("k{i:06}").as_bytes(), ts(i, 0), &[b'v'; 1024]).unwrap();
    }
    lsm.flush();
    // The file is created first. Then each step takes 64 KiB of the 400 KiB and yields, and the
    // end of the file takes two more, one to end its last block and one for the filter's keys
    // (its rows are solved in the step that hands out the bytes): the file's bytes are handed
    // out once, at the end, since they are less than a chunk.
    let Polled::Op(create) = lsm.poll_io_step(NOW) else { panic!("the flush starts") };
    let done = disk.execute(create);
    lsm.on_io_done(done, NOW);
    let mut yields = 0;
    let write = loop {
        match lsm.poll_io_step(NOW) {
            Polled::More => yields += 1,
            Polled::Op(op) => break op,
            Polled::Idle => panic!("a flush in progress"),
        }
    };
    assert!((7..=9).contains(&yields), "{yields} yields for 400 KiB");
    let done = disk.execute(write);
    lsm.on_io_done(done, NOW);
    // Whoever has nothing else to serve asks for the next operation and gets it, however
    // many steps it takes.
    lsm.run_io(&mut disk, NOW);
    for i in 401..=800u64 {
        lsm.put(G, i, format!("k{i:06}").as_bytes(), ts(i, 0), &[b'v'; 1024]).unwrap();
    }
    lsm.flush();
    let op = lsm.poll_io(NOW).expect("the second flush starts");
    let done = disk.execute(op);
    lsm.on_io_done(done, NOW);
    assert!(lsm.poll_io(NOW).is_some(), "its bytes, with every step taken");
    lsm.run_io(&mut disk, NOW);
    let view = lsm.view();
    let found = common::get(&mut lsm, &mut disk, &view, b"k000400", ts(900, 0));
    assert!(found.is_some(), "flushed and read back");
}

/// The end of a file goes in steps too: the filter of a file of many short keys took its core
/// 65 ms at once. A flush of 50 000 keys of 20 bytes takes about 16 steps of 64 KiB of entries,
/// and its filter at least 2 × 50 000 / 4096 more: 4096 keys a step, then as many rows.
#[test]
fn the_end_of_a_file_of_many_keys_goes_in_steps() {
    const N: u64 = 50_000;
    let cfg = LsmConfig { memtable_bytes: 64 << 20, ..small() };
    let mut disk = MemDisk::new();
    let mut lsm = open(&cfg, &mut disk);
    for i in 0..N {
        lsm.put(G, i + 1, format!("k{i:06}").as_bytes(), ts(i + 1, 0), b"v").unwrap();
    }
    lsm.flush();
    let yields = run_in_steps(&mut lsm, &mut disk);
    let entries = N * (7 + 12 + 1);
    let fill = entries.div_ceil(64 << 10) + 1;
    let filter = 2 * (N / 4096);
    assert!(yields as u64 >= fill + filter, "{yields} yields");
    let view = lsm.view();
    for i in [0, N / 2, N - 1] {
        let key = format!("k{i:06}");
        let found = common::get(&mut lsm, &mut disk, &view, key.as_bytes(), ts(N + 1, 0));
        assert!(found.is_some(), "{key} flushed and read back");
    }
}

/// The end of a key goes in steps too: a compaction that reaches the end of a key with many
/// versions decides them and writes them 64 KiB at a time, and hands out what it wrote as it
/// goes. With a day of history and a row that every transaction writes, each of the ten rows of
/// a table had some 60 000 versions and the end of each one held its core from 32 to 283 ms.
#[test]
fn the_end_of_a_key_of_many_versions_goes_in_steps() {
    const VERSIONS: u64 = 4_000;
    const VALUE: usize = 1024;
    let cfg = LsmConfig { memtable_bytes: 64 << 20, target_file_bytes: 64 << 20, ..small() };
    let mut disk = MemDisk::new();
    let mut lsm = open(&cfg, &mut disk);
    // Values no codec makes small, each one its own: what a step writes is as large as what it
    // reads.
    let mut seed = 7u64;
    let mut value = || -> Vec<u8> {
        let mut bytes = Vec::with_capacity(VALUE);
        while bytes.len() < VALUE {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            bytes.extend_from_slice(&seed.to_le_bytes()[4..]);
        }
        bytes
    };
    let values: Vec<Vec<u8>> = (0..VERSIONS).map(|_| value()).collect();
    lsm.put(G, 1, b"a", ts(1, 0), b"v").unwrap();
    for (i, v) in (0u64..).zip(&values) {
        lsm.put(G, i + 2, b"hot", ts(i + 2, 0), v).unwrap();
    }
    lsm.put(G, VERSIONS + 2, b"z", ts(VERSIONS + 2, 0), b"v").unwrap();
    lsm.flush();
    lsm.run_io(&mut disk, NOW);
    lsm.compact_all();
    let (mut yields, mut largest) = (0u64, 0usize);
    loop {
        match lsm.poll_io_step(NOW) {
            Polled::Op(op) => {
                if let IoOp::WriteAt { data, .. } = &op {
                    largest = largest.max(data.len());
                }
                let done = disk.execute(op);
                lsm.on_io_done(done, NOW);
            }
            Polled::More => yields += 1,
            Polled::Idle => break,
        }
    }
    // Four megabytes of versions of one key: a step for each 64 KiB the compaction takes from
    // its inputs and another for each 64 KiB it writes of them.
    let steps = VERSIONS * VALUE as u64 / (64 << 10);
    assert!(yields >= 2 * steps - steps / 4, "{yields} yields for {steps} steps of entries");
    // No write is larger than a chunk and what a step adds to it.
    assert!(largest <= cfg.io_chunk_bytes + (128 << 10), "a write of {largest} bytes");
    let view = lsm.view();
    let newest = common::get(&mut lsm, &mut disk, &view, b"hot", ts(VERSIONS + 9, 0));
    assert_eq!(newest.map(|row| row.3).as_ref(), values.last(), "the newest version");
    let old = common::get(&mut lsm, &mut disk, &view, b"hot", ts(100, 0));
    assert_eq!(old.map(|row| (row.1, row.3)), Some((ts(100, 0), values[98].clone())), "an old one");
    for key in [&b"a"[..], b"z"] {
        let found = common::get(&mut lsm, &mut disk, &view, key, ts(VERSIONS + 9, 0));
        assert_eq!(found.map(|row| row.3), Some(b"v".to_vec()), "the keys beside it");
    }
}

#[test]
fn flushes_and_compactions_are_background_and_a_clients_read_is_not() {
    // 012 FR-028: the executor caps the background's bandwidth while the clients' reads wait,
    // so the LSM tells the two apart.
    let cfg = cfg();
    let mut disk = MemDisk::new();
    let mut lsm = open(&cfg, &mut disk);
    let (mut background, mut reads) = (0, 0);
    let mut run = |lsm: &mut Lsm, disk: &mut MemDisk| loop {
        match lsm.poll_io_step(NOW) {
            Polled::Op(op) => {
                if lsm.is_background(&op) {
                    background += 1;
                } else {
                    reads += 1;
                }
                let done = disk.execute(op);
                lsm.on_io_done(done, NOW);
            }
            Polled::More => {}
            Polled::Idle => break,
        }
    };
    fill(&mut lsm, &mut disk, 600, &mut run);
    assert!(background > 0, "the flushes and the compaction wrote");
    assert_eq!(reads, 0, "nobody read for a client");
    // A cold read of a client asks for a block: that operation is not background work.
    let (mut lsm, _) = Lsm::recover(&cfg, &mut disk).unwrap();
    let view = lsm.view();
    let key = format!("k{:06}", 7919 % 600);
    let teseladb_lsm::Lookup::Miss(_) = view.get(&mut lsm, key.as_bytes(), ts(601, 0)) else {
        panic!("the block of a key just recovered is on the disk");
    };
    let Polled::Op(op) = lsm.poll_io_step(NOW) else { panic!("the read of the missing block") };
    assert!(!lsm.is_background(&op), "{op:?}");
}

/// A step of background work says what it ran (004 FR-030): a core that times its steps names
/// the work of one that held it long. On the one-node load a stretch of this work held its core
/// for 131 to 524 ms and nothing said whether it flushed, compacted or installed an outcome.
#[test]
fn a_step_of_background_work_says_what_it_ran() {
    let mut disk = MemDisk::new();
    let mut lsm = open(&cfg(), &mut disk);
    assert_eq!(lsm.last_step(), teseladb_lsm::StepRan::default(), "nothing ran yet");
    let (mut flushed, mut installed) = (false, false);
    let mut jobs = std::collections::BTreeSet::new();
    fill(&mut lsm, &mut disk, 3_000, |l, d| {
        loop {
            let polled = l.poll_io_step(NOW);
            let ran = l.last_step();
            flushed |= ran.flush;
            installed |= ran.install;
            jobs.extend(ran.job);
            match polled {
                Polled::Op(op) => {
                    let done = d.execute(op);
                    l.on_io_done(done, NOW);
                }
                Polled::More => {}
                Polled::Idle => break,
            }
        }
    });
    assert!(flushed, "no step said it flushed");
    assert!(installed, "no step said it installed an outcome");
    assert!(jobs.contains("compact"), "no step said it compacted: {jobs:?}");
    // A step with no job left ran none: at most it went on freeing a flushed memtable.
    assert!(matches!(lsm.poll_io_step(NOW), Polled::Idle));
    let idle = lsm.last_step();
    assert!(!idle.flush && idle.job.is_none() && !idle.install, "{idle:?}");
}

#[test]
fn an_lsm_told_to_hold_leaves_its_flush_for_later_unless_it_presses() {
    let cfg = cfg();
    let mut disk = MemDisk::new();
    let mut lsm = open(&cfg, &mut disk);
    for i in 1..=600u64 {
        let key = format!("k{i:06}");
        lsm.put(G, i, key.as_bytes(), ts(i, 0), &[b'v'; 1024]).unwrap();
    }
    lsm.flush();
    // Held: no step of the flush, and the LSM says it left work behind.
    lsm.hold_background(true);
    assert!(matches!(lsm.poll_io_step(NOW), Polled::Idle));
    assert!(lsm.held_background());
    assert!(matches!(lsm.poll_io_step(NOW), Polled::Idle));
    assert_eq!(lsm.metrics().level_files.iter().sum::<usize>(), 0);
    // No longer held: the flush goes on to its end.
    lsm.hold_background(false);
    run_in_steps(&mut lsm, &mut disk);
    assert!(!lsm.held_background());
    // The two memtables its documents filled.
    assert_eq!(lsm.metrics().level_files.iter().sum::<usize>(), 2);
    // Frozen memtables up to where the writers are slowed: held or not, the flush runs.
    let mut index = 600u64;
    while lsm.pressure() == teseladb_lsm::Pressure::Normal {
        index += 1;
        let key = format!("p{index:06}");
        lsm.put(G, index, key.as_bytes(), ts(index, 0), &[b'v'; 1024]).unwrap();
    }
    lsm.hold_background(true);
    assert!(!matches!(lsm.poll_io_step(NOW), Polled::Idle), "a flush that presses was held");
    assert!(!lsm.held_background());
}
