//! `RangeSm` (005 T008, FR-001, FR-002): every command of `range-commands.md` applied over the
//! core's LSM, the same entries giving the same state on two replicas, and an unknown `kind` or a
//! key outside the range stopping the group instead of being skipped.

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_hlc::Hlc;
use teseladb_lsm::{Lookup, Lsm, LsmConfig, Step};
use teseladb_multiraft::{ApplyCtx, StateMachine};
use teseladb_raftlog::{IoErrno, MemDisk};
use teseladb_range::command::{Command, DedupRecord, Put};
use teseladb_range::doc_count::Change;
use teseladb_range::sm::{
    RangeOutput, RangeSm, dedup_key, last_mark_key, parse_record_value, record_value, split_value,
};
use teseladb_types::{GroupId, Nanos, Rng};

const G: GroupId = GroupId(7);
const START: &[u8] = b"\x01a";
const END: &[u8] = b"\x01z";
const MAX_ROUNDS: usize = 1000;

fn ts(physical: u64) -> Hlc {
    Hlc { physical, logical: 0 }
}

fn cfg() -> LsmConfig {
    LsmConfig { dir: "core-00/lsm".into(), memtable_bytes: 32 << 10, ..LsmConfig::default() }
}

struct Replica {
    disk: MemDisk,
    lsm: Rc<RefCell<Lsm>>,
    sm: RangeSm,
}

impl Replica {
    fn new() -> Replica {
        let mut disk = MemDisk::new();
        let lsm = Rc::new(RefCell::new(Lsm::recover(&cfg(), &mut disk).unwrap().0));
        let sm = RangeSm::open(G, START.to_vec(), END.to_vec(), lsm.clone(), &mut disk).unwrap();
        Replica { disk, lsm, sm }
    }

    /// Flushes everything and starts again from the disk.
    fn restart(self) -> Replica {
        let Replica { mut disk, lsm, .. } = self;
        lsm.borrow_mut().flush();
        lsm.borrow_mut().run_io(&mut disk, Nanos::ZERO);
        drop(lsm);
        let lsm = Rc::new(RefCell::new(Lsm::recover(&cfg(), &mut disk).unwrap().0));
        let sm = RangeSm::open(G, START.to_vec(), END.to_vec(), lsm.clone(), &mut disk).unwrap();
        Replica { disk, lsm, sm }
    }

    fn apply(&mut self, index: u64, at: Hlc, c: &Command) -> Result<RangeOutput, String> {
        let ctx = ApplyCtx { group: G, index, term: 1, ts: at };
        self.sm.apply(&c.encode(), &ctx).map_err(|e| e.0)
    }

    fn get(&mut self, key: &[u8], at: Hlc) -> Option<Vec<u8>> {
        let view = self.lsm.borrow().view();
        for _ in 0..MAX_ROUNDS {
            let found = view.get(&mut self.lsm.borrow_mut(), key, at);
            match found {
                Lookup::Hit(f) => return Some(f.value.to_vec()),
                Lookup::NotFound => return None,
                Lookup::Failed(e) => panic!("{e}"),
                Lookup::Miss(_) => {
                    self.lsm.borrow_mut().run_io(&mut self.disk, Nanos::ZERO);
                }
            }
        }
        panic!("get never finished")
    }

    /// Every visible key of the whole key space at `at`, local keys included.
    fn dump(&mut self, at: Hlc) -> Vec<(Vec<u8>, Vec<u8>)> {
        let view = self.lsm.borrow().view();
        let mut scan = view.scan(b"", b"\xff", at);
        let mut rows = Vec::new();
        for _ in 0..MAX_ROUNDS * 100 {
            let step = scan.next(&mut self.lsm.borrow_mut());
            match step {
                Step::Item(i) => rows.push((i.key, i.value.to_vec())),
                Step::Done => return rows,
                Step::Failed(e) => panic!("{e}"),
                Step::Miss(_) => {
                    self.lsm.borrow_mut().run_io(&mut self.disk, Nanos::ZERO);
                }
            }
        }
        panic!("scan never finished")
    }
}

fn put(key: &[u8], value: &[u8]) -> Put {
    Put { key: key.to_vec(), value_type: 3, value: value.to_vec() }
}

#[test]
fn a_write_puts_and_deletes_at_the_entry_mark() {
    let mut r = Replica::new();
    let w1 = Command::Write {
        puts: vec![put(b"\x01doc1", b"v1"), put(b"\x01doc2", b"v2")],
        deletes: vec![],
        dedup: None,
        live_delta: 0,
        docs: None,
    };
    assert_eq!(r.apply(1, ts(10), &w1), Ok(RangeOutput::Applied { ts: ts(10) }));
    let w2 = Command::Write {
        puts: vec![put(b"\x01doc1", b"v1b")],
        deletes: vec![b"\x01doc2".to_vec()],
        dedup: None,
        live_delta: 0,
        docs: None,
    };
    r.apply(2, ts(20), &w2).unwrap();
    assert_eq!(r.sm.applied_index(), 2);
    let read =
        |r: &mut Replica, k: &[u8], t| r.get(k, ts(t)).map(|v| split_value(&v).unwrap().1.to_vec());
    assert_eq!(read(&mut r, b"\x01doc1", 15), Some(b"v1".to_vec()));
    assert_eq!(read(&mut r, b"\x01doc1", 20), Some(b"v1b".to_vec()));
    assert_eq!(read(&mut r, b"\x01doc2", 15), Some(b"v2".to_vec()));
    assert_eq!(read(&mut r, b"\x01doc2", 20), None);
    assert_eq!(split_value(&r.get(b"\x01doc1", ts(20)).unwrap()).unwrap().0, 3, "value type kept");
    assert_eq!(r.sm.last_mark(), ts(20));
    assert!(r.get(&last_mark_key(G), ts(20)).is_some(), "the last mark is a local key");
}

/// 010 FR-037: the range notes the entry that writes a key past the indexes, where the multikey
/// marks of its indexes are, in the counter its views share. A write of documents and index
/// entries notes nothing, and the note is of the last entry that wrote one.
#[test]
fn the_entry_that_writes_a_multikey_mark_is_noted() {
    use std::sync::atomic::Ordering;
    use teseladb_keys::space::{KeyBuilder, MULTIKEY_MARKS};
    use teseladb_range::sm::RangeState;

    let mut r = Replica::new();
    let noted = r.sm.multikey();
    // A tenant whose keys are in the range of the test, from `01 a` to `01 z`.
    let tenant = u32::from_be_bytes(*b"abcd");
    let under = |index: u32, rest: &[u8]| {
        [KeyBuilder::index_prefix(tenant, 5, index).as_bytes(), rest].concat()
    };
    let write = |puts: Vec<Put>| Command::Write {
        puts,
        deletes: vec![],
        dedup: None,
        live_delta: 0,
        docs: None,
    };
    let plain = write(vec![put(&under(0, b"doc1"), b"d"), put(&under(2, b"entry1"), b"e")]);
    r.apply(1, ts(10), &plain).unwrap();
    assert_eq!(noted.load(Ordering::SeqCst), 0, "documents and index entries are no marks");
    let mark = under(MULTIKEY_MARKS + 2, b"v\0v");
    r.apply(2, ts(20), &write(vec![put(&under(0, b"doc2"), b"d"), put(&mark, b"")])).unwrap();
    assert_eq!(noted.load(Ordering::SeqCst), 2);
    r.apply(3, ts(30), &write(vec![put(&under(0, b"doc3"), b"d")])).unwrap();
    assert_eq!(noted.load(Ordering::SeqCst), 2, "the last entry that wrote one");
    // The mark written again, as every write of a document with an array does.
    r.apply(4, ts(40), &write(vec![put(&mark, b"")])).unwrap();
    assert_eq!(noted.load(Ordering::SeqCst), 4);
}

#[test]
fn the_dedup_record_is_written_with_the_entry() {
    let mut r = Replica::new();
    let record = DedupRecord {
        lsid: 42,
        txn_number: 3,
        stmt_id: 1,
        result: b"n=1".to_vec(),
        reaching: false,
    };
    let w = Command::Write {
        puts: vec![put(b"\x01d", b"x")],
        deletes: vec![],
        dedup: Some(record.clone()),
        live_delta: 0,
        docs: None,
    };
    r.apply(1, ts(10), &w).unwrap();
    let key = dedup_key(G, record.lsid, record.txn_number, record.stmt_id);
    // The record keeps the write's mark before its result (007 FR-022: a split's copy keeps it).
    assert_eq!(r.get(&key, ts(10)), Some(record_value(ts(10), b"n=1")));
    assert_eq!(parse_record_value(&record_value(ts(10), b"n=1")), Some((ts(10), &b"n=1"[..])));
    assert_eq!(parse_record_value(b"short"), None);
    assert!(key < START.to_vec(), "local keys sort before the range's data");
}

#[test]
fn two_replicas_applying_the_same_entries_hold_the_same_state() {
    let mut a = Replica::new();
    let mut b = Replica::new();
    let mut rng = Rng::new(5);
    let mut entries = Vec::new();
    for i in 1..=300u64 {
        let key = |rng: &mut Rng| format!("\x01k{:02}", rng.range(0, 40)).into_bytes();
        let c = match rng.range(0, 10) {
            0 => Command::Noop,
            1 => Command::SetGcThreshold { ts: ts(i * 5) },
            2 => Command::ComputeChecksum { at: ts(i * 10) },
            _ => {
                let mut value = vec![0u8; rng.range(0, 2000) as usize];
                rng.fill(&mut value);
                let k = key(&mut rng);
                Command::Write {
                    puts: vec![put(&k, &value)],
                    deletes: vec![key(&mut rng)],
                    dedup: None,
                    live_delta: 0,
                    docs: None,
                }
            }
        };
        entries.push((i, ts(i * 10), c));
    }
    // `b` restarts halfway: it opens at the last entry its LSM flushed and the log replays the
    // rest (FR-015), as the core does.
    for (i, at, c) in &entries[..150] {
        assert_eq!(a.apply(*i, *at, c), b.apply(*i, *at, c), "entry {i}");
    }
    let mut b = b.restart();
    let reopened = b.sm.applied_index();
    assert!(reopened <= 150 && reopened > 100, "{reopened}");
    for (i, at, c) in &entries[reopened as usize..150] {
        b.apply(*i, *at, c).unwrap();
    }
    for (i, at, c) in &entries[150..] {
        assert_eq!(a.apply(*i, *at, c), b.apply(*i, *at, c), "entry {i}");
    }
    for at in [ts(1_000), ts(3_000), ts(10_000)] {
        assert_eq!(a.dump(at), b.dump(at), "at {at:?}");
    }
    assert_eq!((a.sm.gc_threshold(), a.sm.last_mark()), (b.sm.gc_threshold(), b.sm.last_mark()));
    assert_eq!((a.sm.applied_index(), b.sm.applied_index()), (300, 300));
}

#[test]
fn the_gc_threshold_only_rises_and_survives_a_restart() {
    let mut r = Replica::new();
    r.apply(1, ts(100), &Command::SetGcThreshold { ts: ts(50) }).unwrap();
    r.apply(2, ts(110), &Command::SetGcThreshold { ts: ts(40) }).unwrap();
    assert_eq!(r.sm.gc_threshold(), ts(50));
    let r = r.restart();
    assert_eq!(r.sm.gc_threshold(), ts(50));
    // Entry 2 wrote nothing: the range reopens at 1 and the log replays 2.
    assert_eq!(r.sm.applied_index(), 1);
}

#[test]
fn a_checksum_request_answers_with_its_mark() {
    let mut r = Replica::new();
    let out = r.apply(1, ts(100), &Command::ComputeChecksum { at: ts(90) });
    assert_eq!(out, Ok(RangeOutput::Checksum { at: ts(90) }));
    assert_eq!(r.apply(2, ts(110), &Command::Noop), Ok(RangeOutput::Applied { ts: ts(110) }));
    r.sm.skip(3);
    assert_eq!(r.sm.applied_index(), 3);
}

#[test]
fn an_unknown_kind_or_a_key_outside_the_range_stops_the_group() {
    let mut r = Replica::new();
    let ctx = ApplyCtx { group: G, index: 1, term: 1, ts: ts(10) };
    assert!(r.sm.apply(&9u16.to_le_bytes(), &ctx).is_err());
    for key in [&b"\x01"[..], b"\x01z", b"\x02a", b"\x00local"] {
        let w = Command::Write {
            puts: vec![put(key, b"x")],
            deletes: vec![],
            dedup: None,
            live_delta: 0,
            docs: None,
        };
        assert!(r.apply(1, ts(10), &w).is_err(), "{key:?}");
        let d = Command::Write {
            puts: vec![],
            deletes: vec![key.to_vec()],
            dedup: None,
            live_delta: 0,
            docs: None,
        };
        assert!(r.apply(1, ts(10), &d).is_err(), "{key:?}");
    }
    assert_eq!(r.sm.applied_index(), 0, "nothing was applied");
    assert!(r.dump(ts(99)).is_empty(), "nothing was written");
}

#[test]
fn a_snapshot_restores_only_over_data_the_lsm_already_holds() {
    let mut r = Replica::new();
    r.apply(
        1,
        ts(10),
        &Command::Write {
            puts: vec![put(b"\x01a", b"1")],
            deletes: vec![],
            dedup: None,
            live_delta: 0,
            docs: None,
        },
    )
    .unwrap();
    r.apply(2, ts(20), &Command::SetGcThreshold { ts: ts(5) }).unwrap();
    let snap = r.sm.snapshot();
    // The same node after a restart: its LSM holds the data up to the snapshot.
    let mut r = r.restart();
    r.sm.restore(&snap).unwrap();
    assert_eq!((r.sm.applied_index(), r.sm.gc_threshold(), r.sm.last_mark()), (2, ts(5), ts(10)));
    assert!(r.sm.has_data_for(&snap));
    // A replica without the data refuses: it has to arrive by ingest (FR-012).
    let mut empty = Replica::new();
    assert!(!empty.sm.has_data_for(&snap), "the core waits for the data");
    assert!(empty.sm.has_data_for(&snap[..3]), "restore reports a cut snapshot");
    assert!(empty.sm.restore(&snap).is_err());
    assert!(empty.sm.restore(&snap[..3]).is_err(), "a cut snapshot");
    let mut other = snap.clone();
    other[0] ^= 1;
    assert!(r.sm.restore(&other).is_err(), "another range's snapshot");
    // The state a snapshot holds is at its applied entry, past the index it was asked at when that is lower; a cut
    // snapshot says nothing past that index.
    assert_eq!(r.sm.data_index(&snap, 1), 2);
    assert_eq!(r.sm.data_index(&snap, 9), 9);
    assert_eq!(r.sm.data_index(&snap[..3], 1), 1);
}

/// The core freezes a range's memtable when its LSM wants it and takes the range's snapshot at the freeze: the frozen
/// memtable is pending a flush until the LSM writes it.
#[test]
fn a_frozen_memtable_is_pending_until_it_is_flushed() {
    let mut r = Replica::new();
    assert!(r.sm.snapshots_at_freeze());
    // Past the memtable's 32 KiB.
    let big = vec![7u8; 40 << 10];
    let docs = Command::Write {
        puts: vec![put(b"\x01a", &big)],
        deletes: vec![],
        dedup: None,
        live_delta: 0,
        docs: None,
    };
    assert!(!r.sm.flushes_pending(), "nothing frozen yet");
    r.apply(1, ts(10), &docs).unwrap();
    r.sm.freeze();
    assert!(r.sm.flushes_pending(), "the memtable waits for its flush");
    for _ in 0..MAX_ROUNDS {
        r.lsm.borrow_mut().run_io(&mut r.disk, Nanos::ZERO);
    }
    assert!(!r.sm.flushes_pending(), "flushed");
    assert!(r.get(b"\x01a", ts(10)).is_some_and(|v| v.ends_with(&big)), "its document stays");
}

#[test]
fn a_stopped_core_stops_the_group_without_applying() {
    let mut r = Replica::new();
    let w = Command::Write {
        puts: vec![put(b"\x01a", b"1")],
        deletes: vec![],
        dedup: None,
        live_delta: 0,
        docs: None,
    };
    r.apply(1, ts(10), &w).unwrap();
    r.lsm.borrow_mut().flush();
    r.disk.inject_error("sync", IoErrno::Io);
    r.lsm.borrow_mut().run_io(&mut r.disk, Nanos::ZERO);
    assert!(r.apply(2, ts(20), &w).is_err());
    assert!(r.apply(2, ts(20), &Command::SetGcThreshold { ts: ts(9) }).is_err());
    assert_eq!(r.sm.applied_index(), 1);
}

#[test]
#[should_panic(expected = "bounds of a data range")]
fn a_range_cannot_cover_local_keys() {
    let mut disk = MemDisk::new();
    let lsm = Rc::new(RefCell::new(Lsm::recover(&cfg(), &mut disk).unwrap().0));
    let _ = RangeSm::open(G, b"\x00".to_vec(), END.to_vec(), lsm, &mut disk);
}

#[test]
#[should_panic(expected = "bounds of a data range")]
fn a_range_needs_its_start_below_its_end() {
    let mut disk = MemDisk::new();
    let lsm = Rc::new(RefCell::new(Lsm::recover(&cfg(), &mut disk).unwrap().0));
    let _ = RangeSm::open(G, END.to_vec(), START.to_vec(), lsm, &mut disk);
}

#[test]
#[should_panic(expected = "bounds of a data range")]
fn a_range_opened_while_the_core_runs_cannot_cover_local_keys() {
    let mut disk = MemDisk::new();
    let lsm = Rc::new(RefCell::new(Lsm::recover(&cfg(), &mut disk).unwrap().0));
    let _ = RangeSm::try_open(G, b"\x00".to_vec(), END.to_vec(), lsm);
}

#[test]
#[should_panic(expected = "bounds of a data range")]
fn a_range_opened_while_the_core_runs_needs_its_start_below_its_end() {
    let mut disk = MemDisk::new();
    let lsm = Rc::new(RefCell::new(Lsm::recover(&cfg(), &mut disk).unwrap().0));
    let _ = RangeSm::try_open(G, END.to_vec(), START.to_vec(), lsm);
}

#[test]
fn a_purge_of_keys_that_are_not_the_ranges_idempotence_records_stops_the_group() {
    let mut r = Replica::new();
    let other = dedup_key(GroupId(G.0 + 1), 1, 1, 0);
    for key in [b"\x01doc".to_vec(), other] {
        let purge = Command::PurgeDedup { keys: vec![dedup_key(G, 1, 1, 0), key.clone()] };
        assert!(r.apply(1, ts(10), &purge).is_err(), "{key:?}");
    }
    assert_eq!(r.sm.applied_index(), 0, "nothing was applied");
}

/// The leader's search for expired idempotence records (FR-011) stops at a full batch and skips
/// the records already deleted and those newer than its cutoff.
#[test]
fn a_purge_search_takes_a_batch_of_expired_records_and_skips_the_rest() {
    use teseladb_range::dedup::{PURGE_BATCH, PurgeScan};
    let mut r = Replica::new();
    let write = |stmt_id: u32| Command::Write {
        puts: vec![],
        deletes: vec![],
        dedup: Some(DedupRecord {
            lsid: 7,
            txn_number: 1,
            stmt_id,
            result: vec![],
            reaching: false,
        }),
        live_delta: 0,
        docs: None,
    };
    r.apply(1, ts(10), &write(0)).unwrap();
    r.apply(2, ts(11), &Command::PurgeDedup { keys: vec![dedup_key(G, 7, 1, 0)] }).unwrap();
    let mut index = 2;
    for stmt in 1..=PURGE_BATCH as u32 + 1 {
        index += 1;
        r.apply(index, ts(20), &write(stmt)).unwrap();
        if index % 2_000 == 0 {
            r.lsm.borrow_mut().flush();
            r.lsm.borrow_mut().run_io(&mut r.disk, Nanos::ZERO);
        }
    }
    r.apply(index + 1, ts(1_000), &write(u32::MAX)).unwrap();
    let mut search = PurgeScan::new(&r.lsm, G, ts(500), None);
    let batch = purge_search(&mut r, &mut search);
    assert_eq!(batch.len(), PURGE_BATCH, "one full batch; the rest go in the next round");
    assert!(!batch.contains(&dedup_key(G, 7, 1, 0)), "the deleted record is not purged again");
    assert!(!batch.contains(&dedup_key(G, 7, 1, u32::MAX)), "the newer record stays");
    // The next round goes on at the session of the batch's last record, once the batch is gone.
    let resume = search.resume().map(<[u8]>::to_vec);
    assert_eq!(resume, Some(dedup_key(G, 7, i64::MIN, 0)));
    r.apply(index + 2, ts(1_001), &Command::PurgeDedup { keys: batch }).unwrap();
    let mut next = PurgeScan::new(&r.lsm, G, ts(500), resume.as_deref());
    let rest = purge_search(&mut r, &mut next);
    assert_eq!(rest, vec![dedup_key(G, 7, 1, PURGE_BATCH as u32 + 1)], "what the batch left");
    assert_eq!(next.resume(), None, "this round read every record");
}

/// FR-011: a search over many sessions stops at a full batch of them; one asked to start at a key outside the range's
/// records starts at its first, and a key of the records' interval that is no record is passed over.
#[test]
fn a_purge_search_of_many_sessions_stops_at_a_full_batch() {
    use teseladb_range::dedup::{PURGE_BATCH, PurgeScan};
    let mut r = Replica::new();
    let record = |lsid: u128| Command::Write {
        puts: vec![],
        deletes: vec![],
        dedup: Some(DedupRecord {
            lsid,
            txn_number: 1,
            stmt_id: 0,
            result: vec![],
            reaching: false,
        }),
        live_delta: 0,
        docs: None,
    };
    let sessions = PURGE_BATCH as u64 + 1;
    for lsid in 1..=sessions {
        r.apply(lsid, ts(10), &record(u128::from(lsid))).unwrap();
    }
    let (first, _) = teseladb_range::sm::dedup_interval(G);
    let odd = teseladb_lsm::EntryWrite { key: &first, kind: teseladb_lsm::Kind::Put, value: b"x" };
    r.lsm.borrow_mut().write_entry(G, sessions + 1, ts(11), &[odd]).unwrap();
    let mut search = PurgeScan::new(&r.lsm, G, ts(500), Some(b"\x00"));
    let batch = purge_search(&mut r, &mut search);
    let want: Vec<Vec<u8>> =
        (1..=PURGE_BATCH as u128).map(|lsid| dedup_key(G, lsid, 1, 0)).collect();
    assert_eq!(batch, want, "the first sessions, from the first record");
    assert_eq!(
        search.resume().map(<[u8]>::to_vec),
        Some(dedup_key(G, PURGE_BATCH as u128, i64::MIN, 0))
    );
}

/// The records a purge search finds, reading the blocks it waits for.
fn purge_search(r: &mut Replica, search: &mut teseladb_range::dedup::PurgeScan) -> Vec<Vec<u8>> {
    for _ in 0..MAX_ROUNDS * 100 {
        match search.step(&r.lsm) {
            Some(found) => return found.expect("the LSM answers"),
            None => {
                r.lsm.borrow_mut().run_io(&mut r.disk, Nanos::ZERO);
            }
        }
    }
    panic!("the search does not end");
}

/// A record written after the cutoff is left for a later search, even within one batch.
#[test]
fn a_purge_search_leaves_the_records_newer_than_its_cutoff() {
    use teseladb_range::dedup::PurgeScan;
    let mut r = Replica::new();
    let write = |stmt_id: u32| Command::Write {
        puts: vec![],
        deletes: vec![],
        dedup: Some(DedupRecord {
            lsid: 7,
            txn_number: 1,
            stmt_id,
            result: vec![],
            reaching: false,
        }),
        live_delta: 0,
        docs: None,
    };
    r.apply(1, ts(10), &write(0)).unwrap();
    r.apply(2, ts(1_000), &write(1)).unwrap();
    // One already purged is not taken again.
    r.apply(3, ts(11), &write(2)).unwrap();
    r.apply(4, ts(12), &Command::PurgeDedup { keys: vec![dedup_key(G, 7, 1, 2)] }).unwrap();
    let mut search = PurgeScan::new(&r.lsm, G, ts(500), None);
    assert_eq!(purge_search(&mut r, &mut search), vec![dedup_key(G, 7, 1, 0)]);
    assert_eq!(search.resume(), None);
}

/// 007 FR-012: a closed mark never goes back; a `SetClosedTs` at or below the one kept leaves it.
#[test]
fn a_closed_mark_at_or_below_the_kept_one_leaves_it() {
    use teseladb_range::sm::RangeState;
    let mut r = Replica::new();
    r.apply(1, ts(10), &Command::SetClosedTs { closed: ts(8) }).unwrap();
    r.apply(2, ts(11), &Command::SetClosedTs { closed: ts(5) }).unwrap();
    r.apply(3, ts(12), &Command::SetClosedTs { closed: ts(8) }).unwrap();
    assert_eq!(r.sm.closed_mark(), Some((ts(8), 1)));
}

/// 005 FR-011: a purge names only the range's idempotence records; a key past them is a fault of
/// the log, as one before them is.
#[test]
fn a_purge_of_a_key_past_the_range_s_records_is_refused() {
    let mut r = Replica::new();
    let (start, end) = teseladb_range::sm::dedup_interval(G);
    let before = start[..start.len() - 1].to_vec();
    for key in [end, before] {
        let e = r.apply(1, ts(10), &Command::PurgeDedup { keys: vec![key] }).unwrap_err();
        assert!(e.contains("not one of its idempotence records"), "{e}");
    }
}

/// A document of collection `c` of a tenant whose keys fall inside `[START, END)`.
fn doc_key(c: u32, pk: &[u8]) -> Vec<u8> {
    teseladb_keys::space::KeyBuilder::document_of_pk(0x6100_0000, c, pk).as_bytes().to_vec()
}

fn doc_put(key: &[u8]) -> Put {
    Put { key: key.to_vec(), value_type: teseladb_range::doc_count::DOCUMENT_VALUE, value: vec![9] }
}

#[test]
fn a_counted_write_keeps_each_collections_documents_exact_across_a_restart() {
    // 007 FR-039 (H-004): the counts change with the leader's delta, in the entry's own writes.
    let mut r = Replica::new();
    let coll = (0x6100_0000, 4);
    assert_eq!(r.sm.doc_counts().map(|c| c.len()), Some(0), "a new range counts nothing, exactly");
    let (a, b) = (doc_key(4, b"a"), doc_key(4, b"b"));
    let insert = Command::Write {
        puts: vec![doc_put(&a), doc_put(&b)],
        deletes: vec![],
        dedup: None,
        live_delta: 0,
        docs: Some(vec![(coll, Change::docs(2))]),
    };
    r.apply(1, ts(10), &insert).unwrap();
    let delete = Command::Write {
        puts: vec![],
        deletes: vec![a.clone()],
        dedup: None,
        live_delta: 0,
        docs: Some(vec![(coll, Change::docs(-1))]),
    };
    r.apply(2, ts(20), &delete).unwrap();
    assert_eq!(r.sm.doc_counts().and_then(|c| c.get(&coll)).copied(), Some(1));
    let r = r.restart();
    assert_eq!(r.sm.doc_counts().and_then(|c| c.get(&coll)).copied(), Some(1), "kept on disk");
}

#[test]
fn sized_writes_and_a_sized_recount_keep_the_bytes_of_each_collection_exact() {
    // 007 FR-039 (`collStats`): the bytes of BSON and of keys move with the leader's change.
    let mut r = Replica::new();
    let coll = (0x6100_0000, 4);
    let sized = |n, bytes, keys| Command::Write {
        puts: vec![],
        deletes: vec![],
        dedup: None,
        live_delta: 0,
        docs: Some(vec![(coll, Change::sized(n, bytes, keys))]),
    };
    r.apply(1, ts(10), &sized(2, 200, 40)).unwrap();
    r.apply(2, ts(20), &sized(-1, -90, -20)).unwrap();
    assert!(r.sm.counts().sized());
    assert_eq!(r.sm.counts().sizes.get(&coll), Some(&(110, 20)));
    let mut r = r.restart();
    assert_eq!(r.sm.counts().sizes.get(&coll), Some(&(110, 20)), "kept on disk");
    // A counted write of an earlier format leaves the bytes estimated, not the documents.
    r.apply(3, ts(30), &counted(&doc_key(4, b"z"), 1)).unwrap();
    assert!(r.sm.counts().exact() && !r.sm.counts().sized());
    // The leader's count of the bytes at entry 3, with a sized write after it, makes them exact.
    r.apply(4, ts(40), &sized(1, 50, 10)).unwrap();
    let adjust = Command::AdjustCounts {
        base: 3,
        counts: vec![(coll, 2)],
        sizes: Some(vec![(coll, (150, 30))]),
    };
    r.apply(5, ts(50), &adjust).unwrap();
    assert!(r.sm.counts().sized());
    assert_eq!(r.sm.doc_counts().and_then(|c| c.get(&coll)).copied(), Some(3));
    assert_eq!(r.sm.counts().sizes.get(&coll), Some(&(200, 40)));
    // `collStats` reads the documents with their bytes of BSON and of keys.
    assert_eq!(r.sm.doc_tally(coll), Some((3, 200, 40)));
    assert_eq!(r.sm.doc_tally((0x6100_0000, 9)), Some((0, 0, 0)), "a collection with none");
}

/// 007 FR-039: a leader's count is taken only when the replica can add every counted write since it. A count at an
/// entry before the bytes were left estimated, one at an entry the replica no longer remembers the writes after, and
/// an entry the LSM already held when the range opened all leave the counts as they are; a collection the count
/// finds empty keeps no bytes.
#[test]
fn a_leaders_count_the_replica_cannot_complete_leaves_the_counts_estimated() {
    let mut r = Replica::new();
    let (coll, gone) = ((0x6100_0000, 4), (0x6100_0000, 5));
    let sized = |n, bytes, keys| Command::Write {
        puts: vec![],
        deletes: vec![],
        dedup: None,
        live_delta: 0,
        docs: Some(vec![(coll, Change::sized(n, bytes, keys))]),
    };
    r.apply(1, ts(10), &sized(2, 200, 40)).unwrap();
    r.apply(2, ts(20), &counted(&doc_key(4, b"z"), 1)).unwrap();
    assert!(!r.sm.counts().sized());
    let adjust =
        |base, sizes| Command::AdjustCounts { base, counts: vec![(coll, 3), (gone, 0)], sizes };
    // Counted at entry 1, before the write that left the bytes estimated.
    r.apply(3, ts(30), &adjust(1, Some(vec![(coll, (300, 60)), (gone, (5, 5))]))).unwrap();
    assert!(!r.sm.counts().sized(), "the bytes stay estimated");
    // Counted at entry 3: taken; the empty collection keeps no bytes.
    r.apply(4, ts(40), &adjust(3, Some(vec![(coll, (300, 60)), (gone, (5, 5))]))).unwrap();
    assert!(r.sm.counts().sized());
    assert_eq!(r.sm.counts().sizes.get(&gone), None);
    assert_eq!(r.sm.counts().sizes.get(&coll), Some(&(300, 60)));
    // After a restart, an entry at or below the mark the LSM held changes nothing.
    let mut r = r.restart();
    r.apply(4, ts(40), &adjust(3, Some(vec![(coll, (1, 1))]))).unwrap();
    assert_eq!(r.sm.counts().sizes.get(&coll), Some(&(300, 60)), "the bytes as they were");
}

/// 007 FR-039: a replica remembers a bounded number of counted writes; a leader's count from before the oldest one it
/// remembers is not taken.
#[test]
fn a_count_older_than_the_writes_a_replica_remembers_is_not_taken() {
    let mut r = Replica::new();
    let coll = (0x6100_0000, 4);
    r.apply(1, ts(10), &counted(&doc_key(4, b"z"), 1)).unwrap();
    let sized = Command::Write {
        puts: vec![],
        deletes: vec![],
        dedup: None,
        live_delta: 0,
        docs: Some(vec![(coll, Change::sized(0, 1, 1))]),
    };
    let writes = 16_384 + 2;
    for i in 0..writes {
        r.apply(2 + i, ts(20 + i), &sized).unwrap();
    }
    assert!(!r.sm.counts().sized());
    let adjust = Command::AdjustCounts {
        base: 1,
        counts: vec![(coll, 1)],
        sizes: Some(vec![(coll, (1, 1))]),
    };
    r.apply(2 + writes, ts(20 + writes), &adjust).unwrap();
    assert!(!r.sm.counts().sized(), "it lacks the writes since entry 1");
}

#[test]
fn a_write_of_documents_without_its_change_leaves_the_counts_estimated() {
    let mut r = Replica::new();
    // A write of other keys does not touch them.
    let other = Command::Write {
        puts: vec![put(b"\x01doc1", b"v")],
        deletes: vec![],
        dedup: None,
        live_delta: 0,
        docs: None,
    };
    r.apply(1, ts(10), &other).unwrap();
    assert!(r.sm.doc_counts().is_some());
    let uncounted = Command::Write {
        puts: vec![doc_put(&doc_key(4, b"a"))],
        deletes: vec![],
        dedup: None,
        live_delta: 0,
        docs: None,
    };
    r.apply(2, ts(20), &uncounted).unwrap();
    assert_eq!(r.sm.doc_counts(), None);
    assert_eq!(r.sm.counts().dirty_at, 2);
    let r = r.restart();
    assert_eq!(r.sm.counts().dirty_at, 2, "still estimated after a restart");
}

fn counted(key: &[u8], n: i64) -> Command {
    Command::Write {
        puts: vec![doc_put(key)],
        deletes: vec![],
        dedup: None,
        live_delta: 0,
        docs: Some(vec![((0x6100_0000, 4), Change::docs(n))]),
    }
}

fn uncounted(key: &[u8]) -> Command {
    Command::Write {
        puts: vec![doc_put(key)],
        deletes: vec![],
        dedup: None,
        live_delta: 0,
        docs: None,
    }
}

#[test]
fn a_recount_adds_the_counted_writes_after_its_entry_and_nothing_else() {
    let coll = (0x6100_0000, 4);
    let adjust = |base, n| Command::AdjustCounts { base, counts: vec![(coll, n)], sizes: None };
    // Estimated at 1; the leader counted 5 at entry 2; a counted insert at 3 follows.
    let mut r = Replica::new();
    r.apply(1, ts(10), &uncounted(&doc_key(4, b"a"))).unwrap();
    r.apply(2, ts(20), &counted(&doc_key(4, b"b"), 1)).unwrap();
    r.apply(3, ts(30), &counted(&doc_key(4, b"c"), 1)).unwrap();
    r.apply(4, ts(40), &adjust(2, 5)).unwrap();
    assert_eq!(r.sm.doc_counts().and_then(|c| c.get(&coll)).copied(), Some(6));
    // A write without its change after the recount's entry: it stays estimated.
    let mut r = Replica::new();
    r.apply(1, ts(10), &uncounted(&doc_key(4, b"a"))).unwrap();
    r.apply(2, ts(20), &uncounted(&doc_key(4, b"b"))).unwrap();
    r.apply(3, ts(30), &adjust(1, 5)).unwrap();
    assert_eq!(r.sm.doc_counts(), None);
    // A replica that opened after the recount's entry does not know the writes in between.
    let mut r = Replica::new();
    r.apply(1, ts(10), &uncounted(&doc_key(4, b"a"))).unwrap();
    r.apply(2, ts(20), &counted(&doc_key(4, b"b"), 1)).unwrap();
    let mut r = r.restart();
    r.apply(3, ts(30), &adjust(1, 5)).unwrap();
    assert_eq!(r.sm.doc_counts(), None, "it never takes numbers without the writes after them");
}

#[test]
fn data_ingested_without_an_entry_leaves_the_counts_estimated_across_a_restart() {
    // A restore's ingest (018) adds documents that no entry counted: the counts may not stay exact.
    let mut r = Replica::new();
    r.apply(1, ts(10), &counted(&doc_key(4, b"a"), 1)).unwrap();
    assert!(r.sm.doc_counts().is_some());
    r.sm.data_ingested();
    assert_eq!(r.sm.doc_counts(), None);
    let r = r.restart();
    assert_eq!(r.sm.doc_counts(), None, "still estimated after a restart");
}

const T: teseladb_range::intents::TxnId = teseladb_range::intents::TxnId(41);

/// Intents of transaction [`T`] on `keys`, each replacing its own earlier one when `replaces`.
fn put_intents(keys: &[&[u8]], replaces: Option<Hlc>) -> Command {
    use teseladb_range::command::IntentPut;
    use teseladb_range::intents::{IntentOp, record_key};
    let intents = keys
        .iter()
        .map(|k| IntentPut {
            key: k.to_vec(),
            op: IntentOp::Put {
                value_type: teseladb_range::doc_count::DOCUMENT_VALUE,
                value: vec![7],
            },
            replaces,
        })
        .collect();
    Command::PutIntents { txn: T, record_key: record_key(T), intents }
}

/// The committed resolution of [`T`]'s intents on `keys`, written at `at`, adding `added`
/// documents of collection 4.
fn resolve(keys: &[&[u8]], at: Hlc, added: i64) -> Command {
    use teseladb_range::command::Resolution;
    use teseladb_range::intents::{IntentOp, TxnStatus};
    let op =
        IntentOp::Put { value_type: teseladb_range::doc_count::DOCUMENT_VALUE, value: vec![7] };
    Command::ResolveIntents {
        txn: T,
        status: TxnStatus::Committed,
        commit_ts: at,
        resolutions: keys
            .iter()
            .map(|k| Resolution { key: k.to_vec(), intent_ts: at, commit: Some(op.clone()) })
            .collect(),
        live_delta: 0,
        docs: Some(vec![((0x6100_0000, 4), Change::docs(added))]),
    }
}

/// 007 FR-039: the counts keep the intents not resolved yet on keys of documents. While one is
/// there, the counts lack what its transaction may have committed at or below a reader's mark
/// (its record and its decision may be in another range, led by another node): `count` without a
/// filter and the SQL count read the documents instead. Each resolution takes its key away.
#[test]
fn intents_not_resolved_yet_keep_the_counts_from_standing_for_the_documents() {
    let coll = (0x6100_0000, 4);
    let (a, b, c) = (doc_key(4, b"a"), doc_key(4, b"b"), doc_key(4, b"c"));
    let mut r = Replica::new();
    r.apply(1, ts(10), &counted(&a, 1)).unwrap();
    assert_eq!(r.sm.unresolved_intents(), Some(0));
    // Two intents on documents and one on a key that is no document's.
    r.apply(2, ts(20), &put_intents(&[&b, &c, b"\x01other"], None)).unwrap();
    assert_eq!(r.sm.unresolved_intents(), Some(2));
    assert_eq!(r.sm.doc_counts(), None, "count without a filter reads the documents");
    assert_eq!(r.sm.doc_tally(coll), None);
    assert!(r.sm.counts().exact(), "exact, with intents: no recount (it would stop at them)");
    // The transaction writes `b` again: its intent replaces its own, none is added.
    r.apply(3, ts(30), &put_intents(&[&b], Some(ts(20)))).unwrap();
    assert_eq!(r.sm.unresolved_intents(), Some(2));
    // Kept on disk with the counts.
    let mut r = r.restart();
    assert_eq!(r.sm.unresolved_intents(), Some(2));
    r.apply(4, ts(40), &resolve(&[&b], ts(30), 1)).unwrap();
    assert_eq!(r.sm.unresolved_intents(), Some(1));
    assert_eq!(r.sm.doc_counts(), None);
    r.apply(5, ts(50), &resolve(&[&c], ts(20), 1)).unwrap();
    assert_eq!(r.sm.unresolved_intents(), Some(0));
    assert_eq!(r.sm.doc_counts().and_then(|d| d.get(&coll)).copied(), Some(3));
}

/// 007 FR-039: a snapshot carries exact counts with the intents not resolved yet (a section of
/// its own, after the cold tier's state), and the replica that restores it takes them; one of
/// estimated counts leaves them estimated, as before.
#[test]
fn a_snapshot_carries_the_counts_with_the_intents_not_resolved_yet() {
    let (a, b) = (doc_key(4, b"a"), doc_key(4, b"b"));
    let mut r = Replica::new();
    // Every node of the cluster reads them (the node sets this from Group 0; a core alone has it).
    r.lsm.borrow_mut().set_snapshot_counts(true);
    r.apply(1, ts(10), &counted(&a, 1)).unwrap();
    r.apply(2, ts(20), &put_intents(&[&b], None)).unwrap();
    let snap = r.sm.snapshot();
    let counts = r.sm.counts().clone();
    let mut r = r.restart();
    r.sm.data_ingested();
    assert_eq!(r.sm.unresolved_intents(), None, "estimated before the snapshot");
    r.sm.restore(&snap).unwrap();
    assert_eq!(r.sm.counts(), &counts);
    assert_eq!(r.sm.unresolved_intents(), Some(1));
    assert_eq!(r.sm.doc_counts(), None);
    r.apply(3, ts(30), &resolve(&[&b], ts(20), 1)).unwrap();
    assert_eq!(r.sm.doc_counts().and_then(|d| d.get(&(0x6100_0000, 4))).copied(), Some(2));
    // Estimated counts do not travel: the snapshot ends as before them.
    r.apply(4, ts(40), &uncounted(&doc_key(4, b"z"))).unwrap();
    let estimated = r.sm.snapshot();
    let mut r = r.restart();
    r.sm.restore(&estimated).unwrap();
    assert_eq!(r.sm.unresolved_intents(), None);
    // A section of a version this binary does not know refuses the snapshot (this replica holds
    // the snapshot's data, so the refusal is the section's).
    let mut unknown = snap.clone();
    let tag = snap.len() - counts.encode().len() - 1 - varint_len(counts.encode().len());
    assert_eq!(unknown[tag], 1, "the first version of the section");
    r.sm.restore(&snap).unwrap();
    unknown[tag] = 2;
    assert!(r.sm.restore(&unknown).is_err());
    // The same snapshot as an earlier binary wrote it, with exact counts: it ends before the
    // cold tier's state (none here) and the section. It restores, with the counts estimated.
    assert_eq!(
        snap[tag - 1],
        0,
        "an empty cold tier's state, written only to come before the section"
    );
    let old = &snap[..tag - 1];
    r.sm.restore(old).unwrap();
    assert_eq!(r.sm.unresolved_intents(), None, "estimated: the leader recounts");
    assert_eq!(r.sm.doc_counts(), None);
}

/// The bytes of the length of a `bytes` field as the codec writes it.
fn varint_len(n: usize) -> usize {
    let mut probe = teseladb_types::Encoder::new();
    probe.bytes(&vec![0; n]);
    probe.finish().len() - n
}

/// 007 FR-039: a recount at an entry before intents were put or resolved does not make the counts
/// exact: it says nothing of them.
#[test]
fn a_recount_before_an_entry_of_intents_leaves_the_counts_estimated() {
    let coll = (0x6100_0000, 4);
    let adjust = |base, n| Command::AdjustCounts { base, counts: vec![(coll, n)], sizes: None };
    let (a, b) = (doc_key(4, b"a"), doc_key(4, b"b"));
    let mut r = Replica::new();
    r.apply(1, ts(10), &uncounted(&a)).unwrap();
    r.apply(2, ts(20), &put_intents(&[&b], None)).unwrap();
    r.apply(3, ts(30), &resolve(&[&b], ts(20), 1)).unwrap();
    r.apply(4, ts(40), &adjust(1, 1)).unwrap();
    assert_eq!(r.sm.doc_counts(), None, "the intents of 2 and 3 are not in a count at 1");
    r.apply(5, ts(50), &adjust(4, 2)).unwrap();
    assert_eq!(r.sm.unresolved_intents(), Some(0));
    assert_eq!(r.sm.doc_counts().and_then(|d| d.get(&coll)).copied(), Some(2));
}

/// 007 FR-039: a leader's count changes nothing in counts already exact with their bytes, whether it carries the
/// bytes or not.
#[test]
fn a_count_of_counts_already_exact_and_sized_changes_nothing() {
    let coll = (0x6100_0000, 4);
    let mut r = Replica::new();
    let sized = Command::Write {
        puts: vec![doc_put(&doc_key(4, b"a"))],
        deletes: vec![],
        dedup: None,
        live_delta: 0,
        docs: Some(vec![(coll, Change::sized(1, 10, 2))]),
    };
    r.apply(2, ts(20), &sized).unwrap();
    let before = r.sm.counts().clone();
    assert!(before.exact() && before.sized(), "{before:?}");
    let adjust = |sizes| Command::AdjustCounts { base: 2, counts: vec![(coll, 9)], sizes };
    r.apply(3, ts(30), &adjust(None)).unwrap();
    r.apply(4, ts(40), &adjust(Some(vec![(coll, (90, 18))]))).unwrap();
    assert_eq!(r.sm.counts(), &before, "the counts as they were");
    assert_eq!(r.sm.doc_counts().and_then(|c| c.get(&coll)).copied(), Some(1));
}

/// 007 FR-039: a recount at or after the last entry of intents makes the counts exact with no intent: the number of
/// intents left from before goes, and its key is written 0 so that the next opening does not read it back. A
/// collection whose bytes the count gives as nothing keeps none.
#[test]
fn a_recount_after_the_intents_clears_their_number_and_its_key() {
    let (coll, empty) = ((0x6100_0000, 4), (0x6100_0000, 5));
    let intents_key = local(0x11);
    let mut r = Replica::new();
    r.apply(1, ts(10), &uncounted(&doc_key(4, b"a"))).unwrap();
    r.apply(2, ts(20), &put_intents(&[&doc_key(4, b"b")], None)).unwrap();
    assert_eq!(r.get(&intents_key, ts(20)), Some(1u64.to_be_bytes().to_vec()));
    assert_eq!(r.sm.doc_counts(), None, "estimated");
    let adjust = Command::AdjustCounts {
        base: 2,
        counts: vec![(coll, 1), (empty, 2)],
        sizes: Some(vec![(coll, (40, 8)), (empty, (0, 0))]),
    };
    r.apply(3, ts(30), &adjust).unwrap();
    assert_eq!(r.sm.unresolved_intents(), Some(0));
    assert_eq!(r.get(&intents_key, ts(30)), Some(0u64.to_be_bytes().to_vec()), "its key written 0");
    assert_eq!(r.sm.doc_counts().and_then(|c| c.get(&coll)).copied(), Some(1));
    assert_eq!(r.sm.counts().sizes.get(&coll), Some(&(40, 8)));
    assert_eq!(r.sm.counts().sizes.get(&empty), None, "no bytes, none kept");
    let r = r.restart();
    assert_eq!(r.sm.unresolved_intents(), Some(0), "read back as 0");
}

/// 007 FR-039: a resolution of more intents than the range counts (a number from before the counts were exact)
/// leaves the counts estimated, and the entry writes their key once.
#[test]
fn a_resolution_of_intents_the_counts_never_held_leaves_them_estimated() {
    let (a, b) = (doc_key(4, b"a"), doc_key(4, b"b"));
    let mut r = Replica::new();
    r.apply(1, ts(10), &counted(&a, 1)).unwrap();
    assert_eq!(r.sm.unresolved_intents(), Some(0));
    r.apply(2, ts(20), &resolve(&[&b], ts(20), 1)).unwrap();
    assert_eq!(r.sm.doc_counts(), None, "estimated");
    assert_eq!(r.sm.counts().dirty_at, 2);
    assert_eq!(r.get(&local(0x11), ts(20)), Some(0u64.to_be_bytes().to_vec()));
    let r = r.restart();
    assert_eq!(r.sm.counts().dirty_at, 2, "kept on disk");
}

/// The local key `sub` of the test range.
fn local(sub: u8) -> Vec<u8> {
    let mut k = vec![teseladb_lsm::RAW_KEYS];
    k.extend_from_slice(&G.0.to_be_bytes());
    k.push(sub);
    k
}

/// 007 FR-039 at the cost of a write (the MQL review's row 1): an entry of intents changes the
/// range's number of them in place and writes their own eight-byte key once, whatever its number of
/// keys; the counts are neither copied nor written again. The number comes back from that key
/// after a restart, and a resolution writes it again.
#[test]
fn an_entry_of_intents_writes_their_number_once_and_not_the_counts() {
    let (counts_key, intents_key) = (local(0x0E), local(0x11));
    let (a, b, c) = (doc_key(4, b"a"), doc_key(4, b"b"), doc_key(4, b"c"));
    let mut r = Replica::new();
    r.apply(1, ts(10), &counted(&a, 1)).unwrap();
    let counts_then = r.get(&counts_key, ts(10));
    assert!(counts_then.is_some(), "a counted write writes the counts");
    assert_eq!(r.get(&intents_key, ts(10)), None, "no intent yet: no key");
    r.apply(2, ts(20), &put_intents(&[&b, &c], None)).unwrap();
    assert_eq!(r.get(&counts_key, ts(20)), counts_then, "no new version of the counts");
    assert_eq!(
        r.get(&intents_key, ts(20)),
        Some(2u64.to_be_bytes().to_vec()),
        "one key, two intents"
    );
    assert_eq!(r.sm.unresolved_intents(), Some(2));
    assert_eq!(r.sm.doc_counts(), None);
    let mut r = r.restart();
    assert_eq!(r.sm.unresolved_intents(), Some(2), "read back from its key");
    r.apply(3, ts(30), &resolve(&[&b, &c], ts(20), 2)).unwrap();
    assert_eq!(r.get(&intents_key, ts(30)), Some(0u64.to_be_bytes().to_vec()));
    assert_eq!(r.sm.doc_counts().and_then(|d| d.get(&(0x6100_0000, 4))).copied(), Some(3));
    let r = r.restart();
    assert_eq!(r.sm.unresolved_intents(), Some(0));
}

/// 007 FR-039: the mark of the entry that last wrote the intents' own key, which says from when a
/// counts' key no longer carries the range's present number of intents.
#[test]
fn the_intents_key_mark_is_that_of_the_last_entry_that_changed_their_number() {
    let (a, b) = (doc_key(4, b"a"), doc_key(4, b"b"));
    let mut r = Replica::new();
    assert_eq!(r.sm.stored_intents_mark(), Some(None), "a new range never wrote it");
    r.apply(1, ts(10), &counted(&a, 1)).unwrap();
    assert_eq!(r.sm.stored_intents_mark(), Some(None), "a counted write does not write it");
    r.apply(2, ts(20), &put_intents(&[&b], None)).unwrap();
    assert_eq!(r.sm.stored_intents_mark(), Some(Some(ts(20))));
    r.apply(3, ts(30), &counted(&a, 0)).unwrap();
    assert_eq!(r.sm.stored_intents_mark(), Some(Some(ts(20))), "no intent changed at 3");
    r.apply(4, ts(40), &resolve(&[&b], ts(20), 1)).unwrap();
    assert_eq!(r.sm.stored_intents_mark(), Some(Some(ts(40))));
}
