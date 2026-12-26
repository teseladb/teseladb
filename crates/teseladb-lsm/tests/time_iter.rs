//! Iteration by time (004 story 5, T023, FR-018): `scan_time` returns every version written in
//! `(from, to]` and does not open the files whose timestamps fall outside it.

mod common;

use common::model::{Model, Row};
use common::{Gen, Op, apply, open, small, ts};
use teseladb_keys::Hlc;
use teseladb_lsm::{Commit, Kind, Lsm, LsmConfig, Step, Stop, View};
use teseladb_raftlog::{Disk, MemDisk};
use teseladb_types::{GroupId, Nanos};

const G: GroupId = GroupId(1);

fn by_time(
    lsm: &mut Lsm,
    disk: &mut dyn Disk,
    v: &View,
    start: &[u8],
    end: &[u8],
    from: Hlc,
    to: Hlc,
) -> (Vec<Row>, usize) {
    let mut s = v.scan_time(start, end, from, to);
    let mut out = Vec::new();
    loop {
        match s.next(lsm) {
            Step::Item(i) => out.push((i.key, i.ts, i.kind, i.value.to_vec())),
            Step::Miss(_) => {
                lsm.run_io(disk, Nanos::ZERO);
            }
            Step::Done => return (out, s.sources()),
            Step::Failed(e) => panic!("{e}"),
        }
    }
}

/// [`by_time`] in calls that each take at most `entries` entries of the sources (`TimeScan::next_within`): the same
/// rows, and no call takes more.
fn by_time_in_steps(
    lsm: &mut Lsm,
    disk: &mut dyn Disk,
    v: &View,
    (start, end): (&[u8], &[u8]),
    (from, to): (Hlc, Hlc),
    entries: u64,
) -> Vec<Row> {
    let mut s = v.scan_time(start, end, from, to);
    let mut out = Vec::new();
    loop {
        let before = s.walked();
        let step = s.next_within(lsm, before + entries);
        assert!(s.walked() - before <= entries, "a call took {} entries", s.walked() - before);
        match step {
            None => {}
            Some(Step::Item(i)) => out.push((i.key, i.ts, i.kind, i.value.to_vec())),
            Some(Step::Miss(_)) => {
                lsm.run_io(disk, Nanos::ZERO);
            }
            Some(Step::Done) => return out,
            Some(Step::Failed(e)) => panic!("{e}"),
        }
    }
}

/// The newest version of each key, leaving out the older ones as soon as it is given, and the entries it took and from how many
/// sources.
fn newest(lsm: &mut Lsm, disk: &mut dyn Disk, v: &View) -> (Vec<Row>, (u64, usize)) {
    let mut s = v.scan_time(b"", b"z", ts(0, 0), ts(u64::MAX, 0));
    let mut out = Vec::new();
    loop {
        match s.next(lsm) {
            Step::Item(i) => {
                out.push((i.key, i.ts, i.kind, i.value.to_vec()));
                s.skip_older();
            }
            Step::Miss(_) => {
                lsm.run_io(disk, Nanos::ZERO);
            }
            Step::Done => return (out, (s.walked(), s.sources())),
            Step::Failed(e) => panic!("{e}"),
        }
    }
}

#[test]
fn the_older_versions_of_a_key_are_left_out_without_walking_them() {
    let cfg = LsmConfig { l0_trigger: 100, ..small() };
    let mut disk = MemDisk::new();
    let mut lsm = open(&cfg, &mut disk);
    let mut index = 0;
    // In files with their history, and the last ones in memory.
    for round in 0..4u64 {
        for i in 0..500u64 {
            index += 1;
            let key = format!("k{}", i % 5);
            lsm.put(G, index, key.as_bytes(), ts(index, 0), &index.to_be_bytes()).unwrap();
        }
        if round < 3 {
            lsm.flush();
            lsm.run_io(&mut disk, Nanos::ZERO);
        }
    }
    let v = lsm.view();
    let (rows, (walked, sources)) = newest(&mut lsm, &mut disk, &v);
    let times: Vec<_> = rows.iter().map(|r| r.1).collect();
    assert_eq!(times, (1996..=2000).map(|t| ts(t, 0)).collect::<Vec<_>>());
    // For each key, one entry given and one for each source in which others are left.
    assert!(walked <= 5 * (sources as u64 + 1), "{walked} entries of {sources} sources");
}

#[test]
fn only_the_files_that_overlap_the_interval_are_opened() {
    let cfg = LsmConfig { l0_trigger: 100, ..small() };
    let mut disk = MemDisk::new();
    let mut lsm = open(&cfg, &mut disk);
    // Ten files, each with the writes of 100 timestamps; compaction would mix them, so the test
    // keeps them in level 0.
    let mut index = 0;
    for file in 0..10u64 {
        for i in 0..100u64 {
            index += 1;
            let t = file * 100 + i + 1;
            lsm.put(G, index, format!("k{:03}", t % 37).as_bytes(), ts(t, 0), &t.to_be_bytes())
                .unwrap();
        }
        lsm.flush();
        lsm.run_io(&mut disk, Nanos::ZERO);
    }
    assert_eq!(lsm.metrics().files, 10);
    let v = lsm.view();
    let (rows, sources) = by_time(&mut lsm, &mut disk, &v, b"", b"z", ts(950, 0), ts(1000, 0));
    assert_eq!(rows.len(), 50);
    assert!(rows.iter().all(|r| r.1 > ts(950, 0) && r.1 <= ts(1000, 0)));
    // Each flush left the newest version of its 37 keys in its file and the 63 older ones in
    // the file's history file (FR-031).
    assert_eq!(sources, 2, "only the last file and its history file");
    let (rows, sources) = by_time(&mut lsm, &mut disk, &v, b"", b"z", ts(150, 0), ts(250, 0));
    // The second file with its history file, and the history file of the third: the newest
    // versions the third file holds are all past the interval.
    assert_eq!((rows.len(), sources), (100, 3));
    let (rows, _) = by_time(&mut lsm, &mut disk, &v, b"k010", b"k020", ts(0, 0), ts(2000, 0));
    assert!(
        rows.iter()
            .all(|r| r.0.as_slice() >= b"k010".as_slice() && r.0.as_slice() < b"k020".as_slice())
    );
    // Keys below every file: no file is opened.
    let (rows, sources) = by_time(&mut lsm, &mut disk, &v, b"a", b"k000", ts(0, 0), ts(2000, 0));
    assert_eq!((rows.len(), sources), (0, 0));
}

/// Who merges a scan with another one asks for the keys up to where that one is: nothing after them is walked, and what is
/// asked for later goes on from there.
#[test]
fn a_scan_goes_no_further_than_the_key_it_is_told() {
    let mut disk = MemDisk::new();
    let mut lsm = open(&small(), &mut disk);
    let key = |i: u64| format!("k{i:03}").into_bytes();
    for i in 0..200 {
        lsm.put(G, i + 1, &key(i % 100), ts(i + 1, 0), b"v").unwrap();
        if i == 120 {
            lsm.flush();
            lsm.run_io(&mut disk, Nanos::ZERO);
        }
    }
    let v = lsm.view();
    let (all, _) = by_time(&mut lsm, &mut disk, &v, b"", b"z", ts(0, 0), ts(500, 0));
    let mut s = v.scan_time(b"", b"z", ts(0, 0), ts(500, 0));
    let mut out: Vec<Row> = Vec::new();
    for last in [Some(key(9)), Some(b"k0095".to_vec()), Some(key(50)), None] {
        loop {
            match s.next_up_to(&mut lsm, u64::MAX, last.as_deref()) {
                Ok(Step::Item(i)) => out.push((i.key, i.ts, i.kind, i.value.to_vec())),
                Ok(Step::Miss(_)) => {
                    lsm.run_io(&mut disk, Nanos::ZERO);
                }
                Ok(Step::Done) => {
                    assert_eq!(last, None);
                    break;
                }
                Ok(Step::Failed(e)) => panic!("{e}"),
                Err(stop) => {
                    let last = last.as_ref().expect("a last key");
                    assert_eq!(stop, Stop::Past);
                    let upto = all.iter().filter(|r| r.0 <= *last).count();
                    assert_eq!((out.len(), s.walked()), (upto, upto as u64), "{last:?}");
                    break;
                }
            }
        }
    }
    assert_eq!(out, all);
    let mut s = v.scan_time(b"", b"z", ts(0, 0), ts(500, 0));
    let limit = loop {
        match s.next_up_to(&mut lsm, 1, Some(&key(50))) {
            Ok(Step::Miss(_)) => _ = lsm.run_io(&mut disk, Nanos::ZERO),
            Ok(_) => {}
            Err(stop) => break stop,
        }
    };
    assert_eq!((limit, s.walked()), (Stop::Limit, 1));
}

#[test]
fn deletions_and_commits_show_and_resolved_intents_do_not() {
    let mut disk = MemDisk::new();
    let mut lsm = open(&small(), &mut disk);
    lsm.put(G, 1, b"a", ts(10, 0), b"1").unwrap();
    lsm.delete(G, 2, b"a", ts(20, 0)).unwrap();
    lsm.put_intent(G, 3, b"b", ts(30, 0), b"txn").unwrap();
    lsm.flush();
    lsm.run_io(&mut disk, Nanos::ZERO);
    let commit = Commit { ts: ts(40, 0), kind: Kind::Put, value: b"2" };
    lsm.resolve_intent(G, 4, b"b", ts(30, 0), Some(commit)).unwrap();
    lsm.delete_range(G, 5, b"c", b"d", ts(45, 0)).unwrap();
    let v = lsm.view();
    let (rows, _) = by_time(&mut lsm, &mut disk, &v, b"", b"z", ts(0, 0), ts(50, 0));
    let got: Vec<(Vec<u8>, Hlc, Kind)> = rows.into_iter().map(|r| (r.0, r.1, r.2)).collect();
    assert_eq!(
        got,
        vec![
            (b"a".to_vec(), ts(20, 0), Kind::Delete),
            (b"a".to_vec(), ts(10, 0), Kind::Put),
            (b"b".to_vec(), ts(40, 0), Kind::Put),
        ]
    );
    let s = v.scan_time(b"", b"z", ts(0, 0), ts(50, 0));
    assert_eq!(s.tombstones().len(), 0, "tombstones are known once the scan opens");
    let mut s = v.scan_time(b"", b"z", ts(40, 0), ts(50, 0));
    while !matches!(s.next(&mut lsm), Step::Done) {
        lsm.run_io(&mut disk, Nanos::ZERO);
    }
    assert_eq!(s.tombstones().len(), 1);
}

#[test]
fn random_histories_match_the_model_by_time() {
    for seed in 1..=6 {
        let mut disk = MemDisk::new();
        let mut lsm = open(&small(), &mut disk);
        let mut ops = Gen::new(seed, 40);
        let mut model = Model::default();
        let mut index = 0;
        for n in 0..2000 {
            let op = ops.next(&model);
            if matches!(op, Op::Get { .. } | Op::Scan { .. }) {
                continue;
            }
            apply(&op, &mut lsm, &mut model, &mut disk, &mut index);
            if n % 250 == 0 {
                let v = lsm.view();
                let (f, t) = (ts(0, 0), ts(u64::MAX, 0));
                let mut rows = by_time(&mut lsm, &mut disk, &v, b"", b"z", f, t).0;
                rows.dedup_by(|a, b| a.0 == b.0);
                assert_eq!(newest(&mut lsm, &mut disk, &v).0, rows, "seed {seed}, op {n}");
                for (from, to) in [(0, 50), (100, 400), (300, 2000), (0, u64::MAX)] {
                    let (f, t) = (ts(from, u32::MAX), ts(to, 0));
                    let (rows, _) = by_time(&mut lsm, &mut disk, &v, b"k005", b"k030", f, t);
                    assert_eq!(
                        rows,
                        model.between(b"k005", b"k030", f, t),
                        "seed {seed}, op {n}, ({from}, {to}]"
                    );
                    // One key alone, whose files are opened as they are needed.
                    for key in 5..30 {
                        let key = format!("k{key:03}").into_bytes();
                        let after = [&key[..], &[0]].concat();
                        let one = by_time(&mut lsm, &mut disk, &v, &key, &after, f, t).0;
                        let of_it: Vec<Row> = rows.iter().filter(|r| r.0 == key).cloned().collect();
                        assert_eq!(one, of_it, "seed {seed}, op {n}, ({from}, {to}], {key:?}");
                    }
                    // In calls of one entry or three (023 FR-044), the same rows.
                    for entries in [1, 3] {
                        let span = (&b"k005"[..], &b"k030"[..]);
                        let stepped =
                            by_time_in_steps(&mut lsm, &mut disk, &v, span, (f, t), entries);
                        assert_eq!(stepped, rows, "seed {seed}, op {n}, {entries} a call");
                    }
                }
            }
        }
    }
}

/// Whoever writes a key looks at its newest version: the files that only have older ones, and those that say they do not have
/// it, are not read for that.
#[test]
fn the_newest_versions_of_one_key_are_read_from_no_more_files_than_have_them() {
    let cfg = LsmConfig { l0_trigger: 100, ..small() };
    let mut disk = MemDisk::new();
    let mut lsm = open(&cfg, &mut disk);
    let mut index = 0;
    let mut put = |lsm: &mut Lsm, key: &str| {
        index += 1;
        lsm.put(G, index, key.as_bytes(), ts(index, 0), &index.to_be_bytes()).unwrap();
    };
    for file in 0..10 {
        for key in ["a", "k", "z"] {
            put(&mut lsm, key);
        }
        put(&mut lsm, &format!("once{file}"));
        lsm.flush();
        lsm.run_io(&mut disk, Nanos::ZERO);
    }
    assert_eq!(lsm.metrics().files, 10);
    let v = lsm.view();
    let first = |lsm: &mut Lsm, disk: &mut MemDisk, key: &str, versions: usize| {
        let end = [key.as_bytes(), &[0]].concat();
        let mut s = v.scan_time(key.as_bytes(), &end, ts(0, 0), ts(u64::MAX, 0));
        let mut found = Vec::new();
        while found.len() < versions {
            match s.next(lsm) {
                Step::Item(i) => found.push(i.ts),
                Step::Miss(_) => _ = lsm.run_io(disk, Nanos::ZERO),
                Step::Done => break,
                Step::Failed(e) => panic!("{e}"),
            }
        }
        (found, s.sources())
    };
    assert_eq!(first(&mut lsm, &mut disk, "k", 1), (vec![ts(38, 0)], 1));
    assert_eq!(first(&mut lsm, &mut disk, "k", 2), (vec![ts(38, 0), ts(34, 0)], 2));
    // The only one of its key, and there may be more: the other files say that they do not have it.
    assert_eq!(first(&mut lsm, &mut disk, "once3", 2), (vec![ts(16, 0)], 1));
    assert_eq!(first(&mut lsm, &mut disk, "never", 2), (vec![], 0));
    assert_eq!(first(&mut lsm, &mut disk, "k", 20).1, 10);
}

/// A memtable that had nothing as new as what was given may have it by the time the scan gets there.
#[test]
fn what_is_written_while_the_versions_of_a_key_are_read_does_not_show() {
    let mut disk = MemDisk::new();
    let mut lsm = open(&LsmConfig { l0_trigger: 100, ..small() }, &mut disk);
    lsm.put(G, 1, b"k", ts(50, 0), b"file").unwrap();
    lsm.flush();
    lsm.run_io(&mut disk, Nanos::ZERO);
    lsm.put(G, 2, b"k", ts(40, 0), b"memory").unwrap();
    let mut s = lsm.view().scan_time(b"k", b"k\0", ts(0, 0), ts(500, 0));
    let mut given = Vec::new();
    let mut wrote = false;
    loop {
        match s.next(&mut lsm) {
            Step::Item(i) => given.push(i.ts),
            Step::Miss(_) => _ = lsm.run_io(&mut disk, Nanos::ZERO),
            Step::Done => break,
            Step::Failed(e) => panic!("{e}"),
        }
        if !given.is_empty() && !std::mem::replace(&mut wrote, true) {
            lsm.put(G, 3, b"k", ts(60, 0), b"later").unwrap();
        }
    }
    assert_eq!(given, vec![ts(50, 0), ts(40, 0)]);
}

/// The file that has an intent may have marks above those of the source that says it was resolved.
#[test]
fn an_intent_resolved_after_its_file_was_written_does_not_show_for_its_key_alone() {
    let mut disk = MemDisk::new();
    let mut lsm = open(&LsmConfig { l0_trigger: 100, ..small() }, &mut disk);
    lsm.put_intent(G, 1, b"b", ts(30, 0), b"txn").unwrap();
    lsm.put(G, 2, b"a", ts(90, 0), b"1").unwrap();
    lsm.flush();
    lsm.run_io(&mut disk, Nanos::ZERO);
    lsm.resolve_intent(G, 3, b"b", ts(30, 0), None).unwrap();
    lsm.flush();
    lsm.run_io(&mut disk, Nanos::ZERO);
    let v = lsm.view();
    let (rows, _) = by_time(&mut lsm, &mut disk, &v, b"b", b"b\0", ts(0, 0), ts(500, 0));
    assert_eq!(rows, vec![]);
}

#[test]
fn a_time_scan_leaves_files_outside_its_range_and_stays_finished() {
    let mut disk = MemDisk::new();
    let mut lsm = open(&LsmConfig { l0_trigger: 100, ..small() }, &mut disk);
    lsm.put(G, 1, b"a", ts(5, 0), b"1").unwrap();
    lsm.flush();
    lsm.put(G, 2, b"m", ts(6, 0), b"2").unwrap();
    lsm.flush();
    lsm.run_io(&mut disk, Nanos::ZERO);
    let v = lsm.view();
    let (rows, sources) = by_time(&mut lsm, &mut disk, &v, b"b", b"z", ts(0, 0), ts(10, 0));
    assert_eq!((rows.len(), sources), (1, 1));
    let mut s = v.scan_time(b"", b"z", ts(0, 0), ts(10, 0));
    while !matches!(s.next(&mut lsm), Step::Done) {
        lsm.run_io(&mut disk, Nanos::ZERO);
    }
    assert_eq!(s.next(&mut lsm), Step::Done);
}

#[test]
fn a_time_scan_on_a_stopped_core_fails() {
    let mut disk = MemDisk::new();
    let mut lsm = open(&small(), &mut disk);
    lsm.put(G, 1, b"a", ts(5, 0), b"1").unwrap();
    lsm.flush();
    disk.inject_error("sync", teseladb_raftlog::IoErrno::Io);
    lsm.run_io(&mut disk, Nanos::ZERO);
    let v = lsm.view();
    let mut s = v.scan_time(b"", b"z", ts(0, 0), ts(10, 0));
    assert!(matches!(s.next(&mut lsm), Step::Failed(_)));
}
