//! Exporting and ingesting (004 story 4, T021, FR-009): an interval exported at a timestamp and
//! ingested into an empty LSM reads the same at every timestamp up to it; ingesting where there
//! is data is refused until a range tombstone and a compaction clear it.

mod common;

use common::{get, open, scan, small, ts};
use teseladb_keys::Hlc;
use teseladb_lsm::{Codec, Commit, FileRef, GcTable, Kind, Lsm, LsmConfig, LsmError};
use teseladb_raftlog::{Disk, FileId, IoOp, MemDisk};
use teseladb_types::{Bytes, GroupId, Nanos};

const G: GroupId = GroupId(1);

fn key(i: u64) -> Vec<u8> {
    format!("k{i:06}").into_bytes()
}

/// Runs the export and returns its files.
fn export(lsm: &mut Lsm, disk: &mut MemDisk, start: &[u8], end: &[u8], at: Hlc) -> Vec<FileRef> {
    let id = lsm.export(start, end, at, "export".into());
    let done = lsm.run_io(disk, Nanos::ZERO);
    let (got, files) = done.exported.into_iter().next().expect("the export finished");
    assert_eq!(got, id);
    files
}

/// Copies files to another disk, as a snapshot travels to another node.
fn send(files: &[FileRef], from: &mut MemDisk, to: &mut MemDisk) -> Vec<FileRef> {
    files
        .iter()
        .enumerate()
        .map(|(i, f)| {
            let data = from.read_all(&f.path).unwrap();
            assert_eq!(data.len() as u64, f.size);
            let path = std::path::PathBuf::from("incoming").join(f.path.file_name().unwrap());
            let id = FileId(900 + i as u32);
            to.execute(IoOp::Create { file: id, path: path.clone(), prealloc: 0 });
            to.execute(IoOp::WriteAt {
                file: id,
                offset: 0,
                data: Bytes::from_vec(data),
                batch: 0,
            });
            to.execute(IoOp::Sync { file: id, batch: 0 });
            to.execute(IoOp::Close { file: id });
            FileRef::new(path, f.size)
        })
        .collect()
}

fn ingest(
    lsm: &mut Lsm,
    disk: &mut MemDisk,
    files: Vec<FileRef>,
    start: &[u8],
    end: &[u8],
) -> Result<(), LsmError> {
    let id = lsm.ingest(files, start, end);
    let done = lsm.run_io(disk, Nanos::ZERO);
    let (got, result) = done.ingested.into_iter().next().expect("the ingestion finished");
    assert_eq!(got, id);
    result
}

/// One step of background work of `lsm` on `disk`, as a core takes it once a turn: the exports that ended in it.
fn step(lsm: &mut Lsm, disk: &mut MemDisk) -> Vec<u64> {
    let polled = lsm.poll_io_step(Nanos::ZERO);
    let mut ended: Vec<u64> =
        lsm.take_completions().exported.into_iter().map(|(id, _)| id).collect();
    if let teseladb_lsm::Polled::Op(op) = polled {
        let done = disk.execute(op);
        ended.extend(lsm.on_io_done(done, Nanos::ZERO).exported.into_iter().map(|(id, _)| id));
    }
    ended
}

/// An export waits only for the memtables that held writes when it was asked for, not for those frozen after it
/// (lane STOR: with a range changing core every second, each new export and clearing froze the memtable again,
/// the export at the head of the queue waited for no memtable to be left unflushed, and the exports and the
/// ingestions behind it waited up to 78 s while their ranges served nothing).
#[test]
fn an_export_ends_while_writes_and_other_exports_keep_coming() {
    let mut disk = MemDisk::new();
    let mut lsm = open(&small(), &mut disk);
    let mut index = 0;
    let mut put = |lsm: &mut Lsm, g: GroupId, k: &[u8]| {
        index += 1;
        lsm.put(g, index, k, ts(10, 0), b"value").unwrap();
    };
    put(&mut lsm, G, b"a0");
    let first = lsm.export(b"a", b"b", ts(20, 0), "first".into());
    // A write of another range and the export of yet another range every step: as many as a core asks for while
    // the collections made one after another are cut into ranges and moved to their cores.
    let mut ended = None;
    for i in 0..2_000u32 {
        let other = GroupId(10 + u64::from(i));
        put(&mut lsm, other, format!("c{i:06}").as_bytes());
        let (start, end) = (format!("d{i:06}"), format!("d{i:06}z"));
        lsm.export(start.as_bytes(), end.as_bytes(), ts(20, 0), format!("other-{i}").into());
        if step(&mut lsm, &mut disk).contains(&first) {
            ended = Some(i);
            break;
        }
    }
    assert!(ended.is_some_and(|i| i < 100), "the first export ended at step {ended:?}");
}

/// An ingestion goes ahead of the exports queued before it, which touch none of its keys: the range it brings
/// serves nothing until it is in, while a range being exported goes on serving (lane STOR: behind a core's queued
/// exports, the ranges handed to it waited up to 54 s without serving).
#[test]
fn an_ingestion_goes_ahead_of_the_exports_queued_before_it() {
    let mut disk = MemDisk::new();
    let mut lsm = open(&small(), &mut disk);
    let exports: Vec<u64> = (0..30u64)
        .map(|i| {
            lsm.put(GroupId(10 + i), i + 1, format!("a{i:03}").as_bytes(), ts(10, 0), b"v")
                .unwrap();
            let (start, end) = (format!("a{i:03}"), format!("a{i:03}z"));
            lsm.export(start.as_bytes(), end.as_bytes(), ts(20, 0), format!("e-{i}").into())
        })
        .collect();
    let ingest = lsm.ingest(Vec::new(), b"x", b"y");
    let mut exported = 0;
    for _ in 0..100_000 {
        let polled = lsm.poll_io_step(Nanos::ZERO);
        let mut done = lsm.take_completions();
        if let teseladb_lsm::Polled::Op(op) = polled {
            let c = lsm.on_io_done(disk.execute(op), Nanos::ZERO);
            done.exported.extend(c.exported);
            done.ingested.extend(c.ingested);
        }
        exported += done.exported.iter().filter(|(id, _)| exports.contains(id)).count();
        if done.ingested.iter().any(|(id, r)| *id == ingest && r.is_ok()) {
            break;
        }
    }
    assert!(exported < 2, "{exported} exports ended before the ingestion");
}

/// An ingestion never goes ahead of a request queued before it over its keys: a range that left the core and came
/// back is dropped first and ingested then, not the other way round.
#[test]
fn an_ingestion_waits_for_a_request_over_its_keys_queued_before_it() {
    let mut disk = MemDisk::new();
    let mut lsm = open(&small(), &mut disk);
    for i in 0..30u64 {
        lsm.put(GroupId(10 + i), i + 1, format!("a{i:03}").as_bytes(), ts(10, 0), b"v").unwrap();
        let (start, end) = (format!("a{i:03}"), format!("a{i:03}z"));
        lsm.export(start.as_bytes(), end.as_bytes(), ts(20, 0), format!("e-{i}").into());
    }
    lsm.put(G, 100, b"x5", ts(10, 0), b"v").unwrap();
    let dropped = lsm.drop_range(G, vec![(b"x".to_vec(), b"y".to_vec())]);
    let ingest = lsm.ingest(Vec::new(), b"x", b"y");
    let mut order = Vec::new();
    for _ in 0..100_000 {
        let polled = lsm.poll_io_step(Nanos::ZERO);
        let mut done = lsm.take_completions();
        if let teseladb_lsm::Polled::Op(op) = polled {
            let c = lsm.on_io_done(disk.execute(op), Nanos::ZERO);
            done.cleared.extend(c.cleared);
            done.ingested.extend(c.ingested);
        }
        order.extend(done.cleared.into_iter().filter(|id| *id == dropped));
        order.extend(done.ingested.into_iter().map(|(id, _)| id).filter(|id| *id == ingest));
        if order.len() == 2 {
            break;
        }
    }
    assert_eq!(order, [dropped, ingest]);
}

/// Level 0 stays below the limit where writes are refused while exports are always queued: its compaction goes
/// before them once it slows the writers (lane STOR: each export waits for the flush of what was written before
/// it, one more file of level 0 each; with requests always queued no compaction ran, level 0 reached 350 files,
/// writes were refused as overloaded and every export read hundreds of files).
/// An export does not wait while the compaction of a pressed level 0 waits for its pace: that compaction goes
/// before the exports while it has budget to spend, and sets aside for them while it has none (lane STOR3: with
/// the new half of every partition cut exported from the files of its cut, the exports of a core stopped for 34
/// to 63 s at a time behind such a compaction, and the half served nothing until its export ended).
#[test]
fn an_export_does_not_wait_for_a_pressed_compaction_out_of_budget() {
    // Next to nothing a second, and time stands still: the compaction spends its first budget and waits.
    let cfg = LsmConfig { compaction_bytes_per_sec: 1, ..small() };
    let mut disk = MemDisk::new();
    let mut lsm = open(&cfg, &mut disk);
    let mut index = 0;
    while lsm.metrics().level_files[0] < cfg.l0_slow + 2 {
        for i in 0..64u64 {
            index += 1;
            let v = vec![(i % 251) as u8; 512];
            lsm.put(GroupId(10 + i), index, &key(index), ts(10, 0), &v).unwrap();
        }
        lsm.flush();
        for _ in 0..200 {
            step(&mut lsm, &mut disk);
        }
    }
    index += 1;
    lsm.put(G, index, b"x1", ts(10, 0), b"value").unwrap();
    let asked = lsm.export(b"x", b"y", ts(20, 0), "pressed".into());
    let mut ended = None;
    for i in 0..2_000u32 {
        if step(&mut lsm, &mut disk).contains(&asked) {
            ended = Some(i);
            break;
        }
    }
    assert!(ended.is_some(), "the export never ended");
}

/// An export is never passed over for good: ingestions and clearings go ahead of the exports, but one asked while
/// ingestions keep coming one after another ends in a bounded number of steps (lane STOR4: core 1 of an
/// aggregate.slt node began 87 exports in 10 s and ended 12 of them, then none in the 100 s left, while the
/// ranges the other cores handed to it were ingested one after another; its ranges served nothing meanwhile).
#[test]
fn an_export_ends_while_ingestions_keep_coming() {
    let mut disk = MemDisk::new();
    let mut lsm = open(&small(), &mut disk);
    lsm.put(G, 1, b"a0", ts(10, 0), b"value").unwrap();
    let asked = lsm.export(b"a", b"b", ts(20, 0), "starved".into());
    let mut ingesting: Vec<u64> = Vec::new();
    let mut ended = None;
    for i in 0..20_000u32 {
        // Two ingestions always asked: a new one as soon as one ended, as the ranges other cores hand over.
        while ingesting.len() < 2 {
            let start = format!("x{i:06}-{}", ingesting.len());
            let end = format!("{start}z");
            ingesting.push(lsm.ingest(Vec::new(), start.as_bytes(), end.as_bytes()));
        }
        let polled = lsm.poll_io_step(Nanos::ZERO);
        let mut done = lsm.take_completions();
        if let teseladb_lsm::Polled::Op(op) = polled {
            let c = lsm.on_io_done(disk.execute(op), Nanos::ZERO);
            done.exported.extend(c.exported);
            done.ingested.extend(c.ingested);
        }
        ingesting.retain(|id| !done.ingested.iter().any(|(ended, _)| ended == id));
        if done.exported.iter().any(|(id, _)| *id == asked) {
            ended = Some(i);
            break;
        }
    }
    assert!(ended.is_some_and(|i| i < 200), "the export ended at step {ended:?}");
}

/// Many ranges of a core exported at once, each its local keys and its data, as when many collections are made at
/// once and their partitions move to their cores: they share one flush and each takes a handful of disk operations
/// (lane STOR4 measured them on a node: 14 operations and 50 ms each, waiting at the head of the queue for its
/// flush 0 ms in the median; what held them up to 254 s was the jobs that went ahead of them).
#[test]
fn many_exports_asked_at_once_take_a_few_disk_operations_each() {
    const RANGES: u64 = 120;
    let cfg = LsmConfig { compaction_bytes_per_sec: 1 << 40, ..small() };
    let mut disk = MemDisk::new();
    let mut lsm = open(&cfg, &mut disk);
    let local = |i: u64| (format!("L{i:04}"), format!("L{i:04}z"));
    let data = |i: u64| (format!("D{i:04}"), format!("D{i:04}z"));
    // Each range writes its local key and five documents, a few ranges per memtable: their keys end up spread
    // over the files of level 0.
    let mut index = 0;
    for i in 0..RANGES {
        index += 1;
        lsm.put(GroupId(10 + i), index, local(i).0.as_bytes(), ts(10, 0), b"state").unwrap();
        for d in 0..5 {
            index += 1;
            let k = format!("{}-{d}", data(i).0);
            lsm.put(GroupId(10 + i), index, k.as_bytes(), ts(10, 0), &[7u8; 100]).unwrap();
        }
        if i % 20 == 19 {
            lsm.flush();
            lsm.run_io(&mut disk, Nanos::ZERO);
        }
    }
    let files = lsm.metrics().level_files[0];
    let mut asked = Vec::new();
    for i in 0..RANGES {
        for (start, end) in [local(i), data(i)] {
            let dir = format!("out-{start}").into();
            asked.push(lsm.export(start.as_bytes(), end.as_bytes(), ts(20, 0), dir));
        }
    }
    let mut ops = 0u64;
    let mut ended = 0;
    while ended < asked.len() && ops < 1_000_000 {
        let polled = lsm.poll_io_step(Nanos::ZERO);
        let mut done = lsm.take_completions().exported;
        if let teseladb_lsm::Polled::Op(op) = polled {
            ops += 1;
            done.extend(lsm.on_io_done(disk.execute(op), Nanos::ZERO).exported);
        }
        ended += done.iter().filter(|(id, _)| asked.contains(id)).count();
    }
    assert_eq!(ended, asked.len(), "{ended} of {} exports ended", asked.len());
    // Ten each: the reads of its blocks, and the creation, write, sync and closing of its file, with the sync of its
    // directory.
    let each = ops as f64 / asked.len() as f64;
    assert!(each <= 12.0, "{each:.1} disk operations an export ({files} files of level 0)");
    // Each export holds its keys and only them.
    let v = lsm.view();
    assert_eq!(scan(&mut lsm, &mut disk, &v, b"D", b"E", ts(99, 0)).len() as u64, RANGES * 5);
}

/// An export waits only for the memtables that hold something of its interval: one whose keys are all in files
/// starts at once and flushes none of the other ranges' writes (lane STOR4: each export of a range that changed core,
/// and each drop of one that left, froze the memtable and waited for its flush; almost half the disk operations of a
/// core went to those flushes).
#[test]
fn an_export_of_keys_no_memtable_holds_flushes_nothing() {
    let mut disk = MemDisk::new();
    let mut lsm = open(&small(), &mut disk);
    lsm.put(G, 1, b"a0", ts(10, 0), b"value").unwrap();
    lsm.flush();
    lsm.run_io(&mut disk, Nanos::ZERO);
    // Another range writes on: its versions are in the active memtable.
    lsm.put(GroupId(2), 1, b"x0", ts(11, 0), b"other").unwrap();
    let asked = lsm.export(b"a", b"b", ts(20, 0), "files-only".into());
    let done = lsm.run_io(&mut disk, Nanos::ZERO);
    assert!(done.exported.iter().any(|(id, _)| *id == asked), "the export ended");
    assert!(lsm.memtables_bytes().1 > 0, "the other range's writes stay in the active memtable");
    assert!(!lsm.has_frozen());
    // An export of keys the memtable holds still waits for their flush, and has them.
    let held = lsm.export(b"x", b"y", ts(20, 0), "held".into());
    let done = lsm.run_io(&mut disk, Nanos::ZERO);
    let files = done.exported.into_iter().find(|(id, _)| *id == held).expect("ended").1;
    assert!(!files.is_empty(), "the flushed version travels");
    assert_eq!(lsm.memtables_bytes().1, 0, "the memtable that held it was flushed");
}

/// The background jobs go on while memtables are frozen faster than they are flushed: an export ends in a bounded
/// number of steps whatever flushes keep coming (lane STOR4: each flush started as soon as the last one ended, the
/// node froze the memtable for its log over and over, and on one core an export stood still for 90 s, an ingestion
/// for 210 s, and level 0 reached 534 files).
#[test]
fn an_export_ends_while_memtables_keep_freezing() {
    let mut disk = MemDisk::new();
    let mut lsm = open(&small(), &mut disk);
    lsm.put(G, 1, b"a0", ts(10, 0), b"value").unwrap();
    lsm.flush();
    lsm.run_io(&mut disk, Nanos::ZERO);
    let asked = lsm.export(b"a", b"b", ts(20, 0), "frozen-out".into());
    let mut ended = None;
    for i in 0..5_000u64 {
        // Another range writes and its memtable is frozen every step, as the node's relief for its log does.
        let k = format!("x{i:06}");
        lsm.put(GroupId(10 + i), 1, k.as_bytes(), ts(11, 0), &[1u8; 200]).unwrap();
        lsm.flush();
        if step(&mut lsm, &mut disk).contains(&asked) {
            ended = Some(i);
            break;
        }
    }
    assert!(ended.is_some_and(|i| i < 200), "the export ended at step {ended:?}");
}

#[test]
fn level_zero_is_compacted_while_exports_keep_coming() {
    let cfg = LsmConfig { compaction_bytes_per_sec: 1 << 40, ..small() };
    let mut disk = MemDisk::new();
    let mut lsm = open(&cfg, &mut disk);
    let (mut most, mut asked, mut ended) = (0, 0u32, 0u32);
    for i in 0..20_000u64 {
        // A write, then an export of the interval it wrote to, whenever fewer than four wait.
        lsm.put(GroupId(10 + i), i + 1, format!("k{i:06}").as_bytes(), ts(10, 0), b"value")
            .unwrap();
        if asked - ended < 4 {
            let (start, end) = (format!("k{i:06}"), format!("k{i:06}z"));
            lsm.export(start.as_bytes(), end.as_bytes(), ts(20, 0), format!("e-{i}").into());
            asked += 1;
        }
        ended += u32::try_from(step(&mut lsm, &mut disk).len()).unwrap();
        most = most.max(lsm.metrics().level_files[0]);
    }
    assert!(ended > 100, "{ended} exports ended");
    assert!(most < cfg.l0_reject, "level 0 reached {most} files ({ended} exports ended)");
}

#[test]
fn an_exported_interval_reads_the_same_after_ingestion() {
    let cfg = LsmConfig {
        memtable_bytes: 8 << 20,
        target_file_bytes: 8 << 20,
        l1_bytes: 32 << 20,
        cache_bytes: 16 << 20,
        // Time stands still here, so the compactions get no throttle and end at once.
        compaction_bytes_per_sec: 1 << 40,
        ..small()
    };
    let (mut a_disk, mut b_disk) = (MemDisk::new(), MemDisk::new());
    let mut a = open(&cfg, &mut a_disk);
    // About 64 MB: 30 000 keys with two versions of 1 KiB, deletions, an intent, a tombstone,
    // and writes after the export timestamp that must not travel.
    let mut index = 0;
    for round in 0..2u64 {
        for i in 0..30_000u64 {
            index += 1;
            let mut v = vec![(i % 251) as u8; 1024];
            v[0] = round as u8;
            a.put(G, index, &key(i), ts(10 + round * 10, 0), &v).unwrap();
        }
    }
    for i in (0..30_000u64).step_by(97) {
        index += 1;
        a.delete(G, index, &key(i), ts(25, 0)).unwrap();
    }
    a.put_intent(G, index + 1, &key(7), ts(26, 0), b"txn").unwrap();
    a.delete_range(G, index + 2, &key(100), &key(200), ts(27, 0)).unwrap();
    a.put(G, index + 3, &key(8), ts(40, 0), b"after").unwrap();
    a.run_io(&mut a_disk, Nanos::ZERO);
    let at = ts(30, 0);
    let files = export(&mut a, &mut a_disk, &key(0), &key(30_000), at);
    let exported: u64 = files.iter().map(|f| f.size).sum();
    assert!(exported >= 60 << 20, "{exported} bytes");
    let sent = send(&files, &mut a_disk, &mut b_disk);
    let mut b = open(&cfg, &mut b_disk);
    ingest(&mut b, &mut b_disk, sent, &key(0), &key(30_000)).unwrap();
    // The same at every timestamp up to the export's, after a restart too.
    drop(b);
    let mut b = open(&cfg, &mut b_disk);
    let (va, vb) = (a.view(), b.view());
    for read in [ts(5, 0), ts(15, 0), ts(25, 0), ts(26, 0), at] {
        let left = scan(&mut a, &mut a_disk, &va, &key(0), &key(30_000), read);
        let right = scan(&mut b, &mut b_disk, &vb, &key(0), &key(30_000), read);
        assert_eq!(left.len(), right.len(), "at {read:?}");
        assert!(left == right, "at {read:?}");
    }
    assert_eq!(
        get(&mut b, &mut b_disk, &vb, &key(8), ts(50, 0)).unwrap().3[0],
        1,
        "the later write stayed"
    );
    let intent = get(&mut b, &mut b_disk, &vb, &key(7), ts(28, 0)).unwrap();
    assert_eq!(intent.2, Kind::Intent);
}

#[test]
fn ingesting_where_there_is_data_is_refused_until_it_is_cleared() {
    let (mut a_disk, mut b_disk) = (MemDisk::new(), MemDisk::new());
    let mut a = open(&small(), &mut a_disk);
    for i in 0..50 {
        a.put(G, i + 1, &key(i), ts(10, 0), b"from a").unwrap();
    }
    let files = export(&mut a, &mut a_disk, &key(0), &key(50), ts(20, 0));
    let mut b = open(&small(), &mut b_disk);
    b.put(G, 1, &key(25), ts(5, 0), b"local").unwrap();
    let sent = send(&files, &mut a_disk, &mut b_disk);
    // In the memtable.
    assert_eq!(
        ingest(&mut b, &mut b_disk, sent.clone(), &key(0), &key(50)),
        Err(LsmError::IngestOverlap)
    );
    // In a file.
    b.flush();
    b.run_io(&mut b_disk, Nanos::ZERO);
    assert_eq!(
        ingest(&mut b, &mut b_disk, sent.clone(), &key(0), &key(50)),
        Err(LsmError::IngestOverlap)
    );
    // A tombstone alone still counts; once a compaction past the threshold removes it all, the
    // ingestion goes through.
    b.delete_range(G, 2, &key(0), &key(50), ts(6, 0)).unwrap();
    b.flush();
    b.run_io(&mut b_disk, Nanos::ZERO);
    assert_eq!(
        ingest(&mut b, &mut b_disk, sent.clone(), &key(0), &key(50)),
        Err(LsmError::IngestOverlap)
    );
    b.set_gc_thresholds(GcTable::new(vec![(key(0), key(50), ts(7, 0))]));
    b.compact_all();
    b.run_io(&mut b_disk, Nanos::ZERO);
    assert_eq!(b.metrics().files, 0);
    ingest(&mut b, &mut b_disk, sent, &key(0), &key(50)).unwrap();
    let v = b.view();
    assert_eq!(scan(&mut b, &mut b_disk, &v, b"", b"z", ts(30, 0)).len(), 50);
}

#[test]
fn a_file_outside_the_range_or_broken_is_refused() {
    let (mut a_disk, mut b_disk) = (MemDisk::new(), MemDisk::new());
    let mut a = open(&small(), &mut a_disk);
    for i in 0..10 {
        a.put(G, i + 1, &key(i), ts(10, 0), b"v").unwrap();
    }
    let files = export(&mut a, &mut a_disk, &key(0), &key(10), ts(20, 0));
    let sent = send(&files, &mut a_disk, &mut b_disk);
    let mut b = open(&small(), &mut b_disk);
    assert_eq!(
        ingest(&mut b, &mut b_disk, sent.clone(), &key(3), &key(10)),
        Err(LsmError::IngestOverlap)
    );
    let wrong_size = vec![FileRef::new(sent[0].path.clone(), sent[0].size - 1)];
    assert!(matches!(
        ingest(&mut b, &mut b_disk, wrong_size, &key(0), &key(10)),
        Err(LsmError::Corrupt { .. })
    ));
    let short = vec![FileRef::new(sent[0].path.clone(), 4096)];
    assert!(matches!(
        ingest(&mut b, &mut b_disk, short, &key(0), &key(10)),
        Err(LsmError::Corrupt { .. })
    ));
    // The refusals changed nothing: the right ingestion still works.
    ingest(&mut b, &mut b_disk, sent, &key(0), &key(10)).unwrap();
    assert_eq!(b.metrics().files, 1);
}

#[test]
fn an_export_of_part_of_the_keys_takes_only_that_part() {
    let mut disk = MemDisk::new();
    let mut a = open(&small(), &mut disk);
    for i in 0..300 {
        a.put(G, i + 1, &key(i), ts(10, 0), &[3; 200]).unwrap();
    }
    a.put_intent(G, 400, &key(150), ts(12, 0), b"txn").unwrap();
    a.flush();
    a.run_io(&mut disk, Nanos::ZERO);
    a.resolve_intent(
        G,
        401,
        &key(150),
        ts(12, 0),
        Some(Commit { ts: ts(13, 0), kind: Kind::Delete, value: b"" }),
    )
    .unwrap();
    let files = export(&mut a, &mut disk, &key(100), &key(200), ts(20, 0));
    let mut other = MemDisk::new();
    let sent = send(&files, &mut disk, &mut other);
    let mut b = open(&small(), &mut other);
    ingest(&mut b, &mut other, sent, &key(100), &key(200)).unwrap();
    let v = b.view();
    let rows = scan(&mut b, &mut other, &v, b"", b"z", ts(20, 0));
    assert_eq!(rows.len(), 99, "100 keys, one deleted by the commit");
    assert!(rows.iter().all(|r| r.0 >= key(100) && r.0 < key(200)));
    let empty = export(&mut a, &mut disk, b"x", b"y", ts(20, 0));
    assert!(empty.is_empty());
}

#[test]
fn an_export_waits_for_the_flush_a_rotation_held_back() {
    let cfg = LsmConfig { manifest_rotate_bytes: 2 * 4096, ..small() };
    let mut disk = MemDisk::new();
    let mut lsm = open(&cfg, &mut disk);
    // The first page of the manifest is its snapshot; two flushes take it past two pages, and
    // the rotation starts right after the second one.
    for i in 0..2 {
        lsm.put(G, i + 1, &key(i), ts(10, 0), b"v").unwrap();
        lsm.flush();
    }
    loop {
        let op = lsm.poll_io(Nanos::ZERO).expect("work until the rotation");
        let rotation = matches!(&op, IoOp::Create { path, .. }
            if path.file_name().is_some_and(|n| n.to_string_lossy().starts_with("MANIFEST-")));
        let done = disk.execute(op);
        lsm.on_io_done(done, Nanos::ZERO);
        if rotation {
            break;
        }
    }
    // While the rotation runs, a memtable is frozen and an export asked for.
    lsm.put(G, 10, &key(10), ts(11, 0), b"last").unwrap();
    let id = lsm.export(&key(0), &key(20), ts(20, 0), "export".into());
    let done = lsm.run_io(&mut disk, Nanos::ZERO);
    let (got, files) = done.exported.into_iter().next().expect("the export finished");
    assert_eq!(got, id);
    let mut other = MemDisk::new();
    let sent = send(&files, &mut disk, &mut other);
    let mut b = open(&small(), &mut other);
    ingest(&mut b, &mut other, sent, &key(0), &key(20)).unwrap();
    let v = b.view();
    assert_eq!(
        get(&mut b, &mut other, &v, &key(10), ts(20, 0)).unwrap().3,
        b"last",
        "the frozen memtable went in"
    );
}

#[test]
fn an_export_does_not_wait_for_the_compaction_budget() {
    let cfg = LsmConfig { compaction_bytes_per_sec: 4096, ..small() };
    let mut disk = MemDisk::new();
    let mut lsm = open(&cfg, &mut disk);
    for i in 0..200 {
        lsm.put(G, i + 1, &key(i), ts(10, 0), &[1; 100]).unwrap();
    }
    lsm.flush();
    lsm.run_io(&mut disk, Nanos::ZERO);
    lsm.compact_all();
    // The compaction spends its second of budget and stops; once it ends a second later, the
    // budget is below zero and the export still runs.
    let mut now = Nanos::ZERO;
    while lsm.metrics().compactions_total == 0 {
        lsm.run_io(&mut disk, now);
        now = now + Nanos::from_secs(1);
    }
    let id = lsm.export(&key(0), &key(200), ts(20, 0), "export".into());
    let done = lsm.run_io(&mut disk, now);
    assert_eq!(done.exported.first().map(|e| e.0), Some(id));
}

#[test]
fn a_range_snapshot_ingests_two_intervals_and_its_flushed_index_at_once() {
    // 005 FR-012: a range's local keys and its data are two intervals; they arrive in one
    // ingestion with the snapshot's index as the range's flushed index.
    let cfg = LsmConfig { compaction_bytes_per_sec: 1 << 40, ..small() };
    let (mut a_disk, mut b_disk) = (MemDisk::new(), MemDisk::new());
    let mut a = open(&cfg, &mut a_disk);
    a.put(G, 1, b"\x00g1-local", ts(10, 0), b"mark").unwrap();
    for i in 0..200u64 {
        a.put(G, 2 + i, &key(i), ts(20, 0), b"doc").unwrap();
    }
    let local = (b"\x00g1".to_vec(), b"\x00g2".to_vec());
    let data = (b"k".to_vec(), b"l".to_vec());
    let mut files = export(&mut a, &mut a_disk, &local.0, &local.1, ts(99, 0));
    files.extend(export(&mut a, &mut a_disk, &data.0, &data.1, ts(99, 0)));
    let files = send(&files, &mut a_disk, &mut b_disk);
    let mut b = open(&cfg, &mut b_disk);
    let id = b.ingest_range(files.clone(), vec![local.clone(), data.clone()], (G, 201));
    let done = b.run_io(&mut b_disk, Nanos::ZERO);
    assert_eq!(done.ingested, vec![(id, Ok(()))]);
    assert_eq!(b.flushed_index(G), 201);
    let v = b.view();
    assert_eq!(
        get(&mut b, &mut b_disk, &v, b"\x00g1-local", ts(99, 0)).map(|r| r.3),
        Some(b"mark".to_vec())
    );
    assert_eq!(scan(&mut b, &mut b_disk, &v, &data.0, &data.1, ts(99, 0)).len(), 200);
    // After a restart the files and the flushed index are there.
    drop(b);
    let mut b = open(&cfg, &mut b_disk);
    assert_eq!(b.flushed_index(G), 201);
    // Again over the same intervals: refused, nothing changes.
    let again =
        send(&export(&mut a, &mut a_disk, &data.0, &data.1, ts(99, 0)), &mut a_disk, &mut b_disk);
    let id = b.ingest_range(again, vec![local.clone(), data.clone()], (G, 300));
    let done = b.run_io(&mut b_disk, Nanos::ZERO);
    assert_eq!(done.ingested, vec![(id, Err(LsmError::IngestOverlap))]);
    assert_eq!(b.flushed_index(G), 201);
}

#[test]
fn a_file_outside_every_interval_is_refused() {
    let cfg = LsmConfig { compaction_bytes_per_sec: 1 << 40, ..small() };
    let (mut a_disk, mut b_disk) = (MemDisk::new(), MemDisk::new());
    let mut a = open(&cfg, &mut a_disk);
    a.put(G, 1, b"m-outside", ts(10, 0), b"x").unwrap();
    let files = send(&export(&mut a, &mut a_disk, b"m", b"n", ts(99, 0)), &mut a_disk, &mut b_disk);
    let mut b = open(&cfg, &mut b_disk);
    let id = b.ingest_range(
        files,
        vec![(b"a".to_vec(), b"b".to_vec()), (b"k".to_vec(), b"l".to_vec())],
        (G, 5),
    );
    let done = b.run_io(&mut b_disk, Nanos::ZERO);
    assert_eq!(done.ingested, vec![(id, Err(LsmError::IngestOverlap))]);
    assert_eq!(b.flushed_index(G), 0);
}

#[test]
fn an_embedder_that_runs_the_io_gets_what_finished_inside_poll_io() {
    // A job may end inside `poll_io` (an export whose last step needs no I/O): its completion
    // waits there until `take_completions`, so an idle LSM does not keep it forever.
    let cfg = LsmConfig { compaction_bytes_per_sec: 1 << 40, ..small() };
    let mut disk = MemDisk::new();
    let mut lsm = open(&cfg, &mut disk);
    lsm.put(G, 1, &key(1), ts(10, 0), b"v").unwrap();
    let id = lsm.export(b"a", b"z", ts(99, 0), "export".into());
    let mut seen = Vec::new();
    while let Some(op) = lsm.poll_io(Nanos::ZERO) {
        let done = disk.execute(op);
        seen.extend(lsm.on_io_done(done, Nanos::ZERO).exported);
    }
    seen.extend(lsm.take_completions().exported);
    assert_eq!(seen.iter().map(|(i, _)| *i).collect::<Vec<_>>(), vec![id]);
    assert_eq!(lsm.take_completions(), teseladb_lsm::Completions::default(), "taken once");
}

#[test]
fn clearing_a_range_lowers_its_flushed_index_first_and_lets_its_snapshot_in() {
    // 005 FR-012: a replica that held old data of a range empties it before ingesting the
    // range's snapshot. Its flushed index goes back to 0 before anything is deleted, so a crash in
    // between never leaves an index that promises data no longer there.
    let cfg = LsmConfig { compaction_bytes_per_sec: 1 << 40, ..small() };
    let other = GroupId(2);
    let (mut a_disk, mut b_disk) = (MemDisk::new(), MemDisk::new());
    let mut a = open(&cfg, &mut a_disk);
    let mut b = open(&cfg, &mut b_disk);
    for i in 0..300u64 {
        a.put(G, i + 1, &key(i), ts(10, 0), b"new").unwrap();
        b.put(G, i + 1, &key(i), ts(5, 0), b"old").unwrap();
    }
    b.put(G, 400, b"\x00g1-local", ts(5, 0), b"mark").unwrap();
    b.put(other, 7, b"m-other", ts(5, 0), b"kept").unwrap();
    b.flush();
    b.run_io(&mut b_disk, Nanos::ZERO);
    assert_eq!(b.flushed_index(G), 400);
    let intervals = vec![(b"\x00g1".to_vec(), b"\x00g2".to_vec()), (b"k".to_vec(), b"l".to_vec())];
    let id = b.clear_range(G, intervals.clone());
    let done = b.run_io(&mut b_disk, Nanos::ZERO);
    assert_eq!(done.cleared, vec![id]);
    assert_eq!(b.flushed_index(G), 0);
    // A restart keeps the lowered index and the other range.
    drop(b);
    let mut b = open(&cfg, &mut b_disk);
    assert_eq!((b.flushed_index(G), b.flushed_index(other)), (0, 7));
    let v = b.view();
    assert_eq!(get(&mut b, &mut b_disk, &v, &key(3), ts(99, 0)), None, "the old data is gone");
    assert_eq!(
        get(&mut b, &mut b_disk, &v, b"m-other", ts(99, 0)).map(|r| r.3),
        Some(b"kept".to_vec())
    );
    // The snapshot goes in.
    let files = export(&mut a, &mut a_disk, b"k", b"l", ts(99, 0));
    let files = send(&files, &mut a_disk, &mut b_disk);
    let id = b.ingest_range(files, intervals, (G, 300));
    assert_eq!(b.run_io(&mut b_disk, Nanos::ZERO).ingested, vec![(id, Ok(()))]);
    assert_eq!(b.flushed_index(G), 300);
    let v = b.view();
    assert_eq!(
        get(&mut b, &mut b_disk, &v, &key(3), ts(99, 0)).map(|r| r.3),
        Some(b"new".to_vec())
    );
}

/// Runs the I/O of `lsm` until the reset of a clearing of `G` is installed: its flushed index is
/// back at 0, its tombstones wait for their flush and their compaction has not started.
fn until_reset(lsm: &mut Lsm, disk: &mut MemDisk) {
    while lsm.flushed_index(G) != 0 {
        let op = lsm.poll_io(Nanos::ZERO).expect("the clearing goes on");
        let done = disk.execute(op);
        lsm.on_io_done(done, Nanos::ZERO);
    }
}

#[test]
fn a_threshold_handed_while_a_range_clears_waits_for_its_ingest() {
    // 005 FR-012, FR-013: the host hands the thresholds of the core's ranges whenever one goes up,
    // also while another clearing runs. The clearing still removes everything, and the threshold
    // handed meanwhile holds over the ingested snapshot, the clearing's own no longer.
    let cfg = LsmConfig { compaction_bytes_per_sec: 1 << 40, ..small() };
    let intervals = vec![(b"k".to_vec(), b"l".to_vec())];
    for whole_table in [false, true] {
        let (mut a_disk, mut b_disk) = (MemDisk::new(), MemDisk::new());
        let mut a = open(&cfg, &mut a_disk);
        let mut b = open(&cfg, &mut b_disk);
        let mut index = 0;
        for t in [10u64, 20, 30] {
            for i in 0..50u64 {
                index += 1;
                a.put(G, index, &key(i), ts(t, 0), format!("v{t}").as_bytes()).unwrap();
            }
        }
        for i in 0..50u64 {
            b.put(G, i + 1, &key(i), ts(5, 0), b"old").unwrap();
        }
        b.flush();
        b.run_io(&mut b_disk, Nanos::ZERO);
        b.clear_range(G, intervals.clone());
        until_reset(&mut b, &mut b_disk);
        if whole_table {
            b.set_gc_thresholds(GcTable::new(vec![(key(0), key(50), ts(25, 0))]));
        } else {
            b.set_range_gc_threshold(&intervals, ts(25, 0));
        }
        b.run_io(&mut b_disk, Nanos::ZERO);
        assert_eq!(b.metrics().files, 0, "the clearing removed everything");
        let files = export(&mut a, &mut a_disk, b"k", b"l", ts(99, 0));
        let files = send(&files, &mut a_disk, &mut b_disk);
        let id = b.ingest_range(files, intervals.clone(), (G, index));
        assert_eq!(b.run_io(&mut b_disk, Nanos::ZERO).ingested, vec![(id, Ok(()))]);
        // The threshold of 25 drops v10 only: v20 is the newest version at or below it.
        b.compact_all();
        b.run_io(&mut b_disk, Nanos::ZERO);
        let v = b.view();
        let at =
            |b: &mut Lsm, disk: &mut MemDisk, t| get(b, disk, &v, &key(3), ts(t, 0)).map(|r| r.3);
        assert_eq!(at(&mut b, &mut b_disk, 15), None, "{whole_table}");
        assert_eq!(at(&mut b, &mut b_disk, 22), Some(b"v20".to_vec()), "{whole_table}");
        assert_eq!(at(&mut b, &mut b_disk, 35), Some(b"v30".to_vec()), "{whole_table}");
    }
}

/// Sizes for the ingestions under write pressure (004 T039): two levels, every flush compacted.
fn pressure_cfg() -> LsmConfig {
    LsmConfig {
        levels: 2,
        l0_trigger: 1,
        target_file_bytes: 16 << 10,
        compaction_bytes_per_sec: 1 << 40,
        ingest_compaction_bytes_per_sec: 1 << 40,
        ..small()
    }
}

/// An LSM with keys `a…` and `z…` in its last level and, if `upper`, more of them in level 1:
/// with `upper`, every level below level 0 has a file that spans `[m, n)`.
fn around_m(cfg: &LsmConfig, disk: &mut MemDisk, upper: bool) -> Lsm {
    let mut lsm = open(cfg, disk);
    let mut index = 0;
    let mut write = |lsm: &mut Lsm, disk: &mut MemDisk, n: u64| {
        for i in 0..n {
            for side in ["a", "z"] {
                index += 1;
                let k = format!("{side}{i:05}");
                lsm.put(G, index, k.as_bytes(), ts(index, 0), &[side.as_bytes()[0]; 200]).unwrap();
            }
        }
        lsm.flush();
        lsm.run_io(disk, Nanos::ZERO);
    };
    write(&mut lsm, disk, 500);
    lsm.compact_all();
    lsm.run_io(disk, Nanos::ZERO);
    if upper {
        write(&mut lsm, disk, 20);
    }
    lsm
}

/// The interval `[m, n)` exported from an LSM of its own, in more files than the level 0 limit.
fn m_files(cfg: &LsmConfig, to: &mut MemDisk) -> Vec<FileRef> {
    let mut disk = MemDisk::new();
    let mut src = open(&LsmConfig { memtable_bytes: 8 << 20, ..cfg.clone() }, &mut disk);
    for i in 0..2000u64 {
        src.put(G, i + 1, format!("m{i:05}").as_bytes(), ts(i + 1, 0), &[b'm'; 200]).unwrap();
    }
    let files = export(&mut src, &mut disk, b"m", b"n", ts(5000, 0));
    assert!(files.len() > cfg.l0_slow, "{} files", files.len());
    send(&files, &mut disk, to)
}

/// Every key the test wrote reads back: `m…` from the ingestion, `a…` and `z…` from before.
fn reads_everything(lsm: &mut Lsm, disk: &mut MemDisk) {
    let v = lsm.view();
    let rows = scan(lsm, disk, &v, b"a", b"zz", ts(u64::MAX >> 1, 0));
    let count = |p: u8| rows.iter().filter(|r| r.0[0] == p).count();
    assert_eq!((count(b'a'), count(b'm'), count(b'z')), (500, 2000, 500));
}

#[test]
fn an_ingestion_where_every_level_spans_its_interval_makes_room_in_the_last_level() {
    let cfg = pressure_cfg();
    let mut disk = MemDisk::new();
    let mut lsm = around_m(&cfg, &mut disk, true);
    let before = lsm.metrics();
    assert!(before.level_files[1] >= 1 && before.level_files[2] >= 1, "{before:?}");
    let files = m_files(&cfg, &mut disk);
    let n = files.len();
    ingest(&mut lsm, &mut disk, files, b"m", b"n").unwrap();
    let after = lsm.metrics();
    // The files went to the last level, beside the pieces of the file that spanned them.
    assert_eq!(after.level_files[0], 0, "{after:?}");
    assert!(after.level_files[2] >= before.level_files[2] + n, "{after:?}");
    assert_eq!(after.ingest_compactions_total, 1);
    assert!(after.ingest_compaction_bytes_total > 0);
    reads_everything(&mut lsm, &mut disk);
    drop(lsm);
    let mut lsm = open(&cfg, &mut disk);
    reads_everything(&mut lsm, &mut disk);
}

#[test]
fn an_ingestion_with_a_free_level_needs_no_compaction() {
    let cfg = pressure_cfg();
    let mut disk = MemDisk::new();
    let mut lsm = around_m(&cfg, &mut disk, false);
    let files = m_files(&cfg, &mut disk);
    ingest(&mut lsm, &mut disk, files, b"m", b"n").unwrap();
    // The files went to level 1, the deepest free one, and from there down as it filled up.
    let after = lsm.metrics();
    assert_eq!(after.level_files[0], 0, "{after:?}");
    assert_eq!((after.ingest_compactions_total, after.ingest_compaction_bytes_total), (0, 0));
    reads_everything(&mut lsm, &mut disk);
}

#[test]
fn the_compaction_for_an_ingestion_spends_its_own_budget() {
    let rate = 4096;
    let cfg = LsmConfig { ingest_compaction_bytes_per_sec: rate, ..pressure_cfg() };
    let mut disk = MemDisk::new();
    let mut lsm = around_m(&cfg, &mut disk, true);
    let files = m_files(&cfg, &mut disk);
    let id = lsm.ingest(files, b"m", b"n");
    // The other compactions have budget to spare; this one moves `rate` bytes per second.
    let mut seconds = 0u64;
    let result = loop {
        let done = lsm.run_io(&mut disk, Nanos::from_secs(seconds));
        if let Some((got, r)) = done.ingested.into_iter().next() {
            assert_eq!(got, id);
            break r;
        }
        seconds += 1;
        assert!(seconds < 10_000, "the ingestion never ended");
    };
    result.unwrap();
    let moved = lsm.metrics().ingest_compaction_bytes_total;
    // Each second adds `rate`, on top of the first second's; the last operation may overdraw it.
    assert!(
        moved.div_ceil(rate) >= seconds && seconds + 1 >= moved / rate - 1,
        "{moved} {seconds}"
    );
    reads_everything(&mut lsm, &mut disk);
}

#[test]
fn an_export_goes_ahead_of_a_compaction_in_progress() {
    // FR-028: a compaction of 60 KiB with 4 KiB a second of budget takes seconds; the export of
    // a range that changes core does not wait for it.
    let cfg = LsmConfig { compaction_bytes_per_sec: 4096, ..small() };
    let mut disk = MemDisk::new();
    let mut lsm = open(&cfg, &mut disk);
    for round in 0..3u64 {
        for i in 0..200 {
            lsm.put(G, round * 200 + i + 1, &key(i), ts(10 + round, 0), &[round as u8; 100])
                .unwrap();
        }
        lsm.flush();
        lsm.run_io(&mut disk, Nanos::ZERO);
    }
    lsm.compact_all();
    // It spends its second of budget and stops halfway: time stands still.
    lsm.run_io(&mut disk, Nanos::ZERO);
    assert_eq!(lsm.metrics().compactions_total, 0, "the compaction is in progress");
    let id = lsm.export(&key(0), &key(200), ts(20, 0), "export".into());
    let done = lsm.run_io(&mut disk, Nanos::ZERO);
    let (got, files) = done.exported.into_iter().next().expect("the export did not wait");
    assert_eq!(got, id);
    assert_eq!(lsm.metrics().compactions_total, 0, "the compaction still waits for its budget");
    // The compaction goes on where it stopped, and the data reads the same after both.
    let mut now = Nanos::ZERO;
    while lsm.metrics().compactions_total == 0 {
        now = now + Nanos::from_secs(1);
        lsm.run_io(&mut disk, now);
    }
    let v = lsm.view();
    for i in [0, 77, 199] {
        assert_eq!(get(&mut lsm, &mut disk, &v, &key(i), ts(20, 0)).unwrap().3, [2; 100]);
        assert_eq!(get(&mut lsm, &mut disk, &v, &key(i), ts(10, 0)).unwrap().3, [0; 100]);
    }
    // The exported files hold every version, as the files had them when it ran.
    let mut other = MemDisk::new();
    let mut b = open(&cfg, &mut other);
    let sent = send(&files, &mut disk, &mut other);
    ingest(&mut b, &mut other, sent, &key(0), &key(200)).unwrap();
    let v = b.view();
    for i in [0, 77, 199] {
        assert_eq!(get(&mut b, &mut other, &v, &key(i), ts(20, 0)).unwrap().3, [2; 100]);
        assert_eq!(get(&mut b, &mut other, &v, &key(i), ts(11, 0)).unwrap().3, [1; 100]);
    }
}

/// Two ranges side by side in the files of one core: `G` in `[k, l)` with versions and
/// history, `other` around it in `a…` and `m…`, all compacted below level 0.
fn two_ranges(cfg: &LsmConfig, disk: &mut MemDisk) -> Lsm {
    let other = GroupId(2);
    let mut lsm = open(cfg, disk);
    let mut index = 0;
    for t in [10u64, 20, 30] {
        for i in 0..2000u64 {
            index += 1;
            lsm.put(G, index, &key(i), ts(t, 0), &[b'v'; 200]).unwrap();
        }
    }
    for i in 0..200u64 {
        lsm.put(other, i + 1, format!("a{i:04}").as_bytes(), ts(5, 0), &[b'a'; 200]).unwrap();
        lsm.put(other, i + 1, format!("m{i:04}").as_bytes(), ts(5, 0), &[b'm'; 200]).unwrap();
    }
    // Every file below level 0: the flushes and the compactions of level 0 that run between them
    // leave files of level 0 that a compaction of everything started before them did not take.
    for _ in 0..4 {
        lsm.compact_all();
        lsm.run_io(disk, Nanos::ZERO);
        if lsm.metrics().level_files[0] == 0 {
            break;
        }
    }
    assert_eq!(lsm.metrics().level_files[0], 0);
    lsm
}

#[test]
fn dropping_a_range_that_left_removes_its_whole_files_without_a_compaction() {
    // 004 FR-032 (D-166): the files whose keys all fall inside the range leave the version in
    // the manifest record that lowers its flushed index, with their history files, and the
    // core's other files are not rewritten.
    let cfg = LsmConfig { compaction_bytes_per_sec: 1 << 40, codec: Codec::None, ..small() };
    let mut disk = MemDisk::new();
    let mut lsm = two_ranges(&cfg, &mut disk);
    let before = lsm.metrics();
    assert!(before.files >= 4, "{} files", before.files);
    let intervals = vec![(b"k".to_vec(), b"l".to_vec())];
    let id = lsm.drop_range(G, intervals.clone());
    let done = lsm.run_io(&mut disk, Nanos::ZERO);
    assert_eq!(done.cleared, vec![id]);
    let after = lsm.metrics();
    assert_eq!(after.compactions_total, before.compactions_total, "nothing compacted");
    assert!(
        after.files + 3 < before.files,
        "{} files of {}: {before:?}",
        after.files,
        before.files
    );
    assert!(after.history_files < before.history_files || before.history_files == 0);
    assert_eq!(lsm.flushed_index(G), 0);
    // A restart reads the same version from the manifest.
    let files = lsm.metrics().files;
    drop(lsm);
    let mut lsm = open(&cfg, &mut disk);
    assert_eq!((lsm.metrics().files, lsm.flushed_index(G)), (files, 0));
    // What the files left of the range, an ordinary compaction collects.
    lsm.compact_all();
    lsm.run_io(&mut disk, Nanos::ZERO);
    let v = lsm.view();
    assert_eq!(scan(&mut lsm, &mut disk, &v, b"k", b"l", ts(99, 0)).len(), 0);
    assert_eq!(scan(&mut lsm, &mut disk, &v, b"a", b"b", ts(99, 0)).len(), 200);
    assert_eq!(scan(&mut lsm, &mut disk, &v, b"m", b"n", ts(99, 0)).len(), 200);
}

#[test]
fn clearing_a_range_also_removes_its_whole_files_before_compacting() {
    // 004 FR-032: a clearing for an ingest drops the whole files first and still leaves the
    // intervals empty when it ends.
    let cfg = LsmConfig { compaction_bytes_per_sec: 1 << 40, codec: Codec::None, ..small() };
    let mut disk = MemDisk::new();
    let mut lsm = two_ranges(&cfg, &mut disk);
    let id = lsm.clear_range(G, vec![(b"k".to_vec(), b"l".to_vec())]);
    assert_eq!(lsm.run_io(&mut disk, Nanos::ZERO).cleared, vec![id]);
    let v = lsm.view();
    assert_eq!(scan(&mut lsm, &mut disk, &v, b"k", b"l", ts(99, 0)).len(), 0);
    assert_eq!(scan(&mut lsm, &mut disk, &v, b"a", b"b", ts(99, 0)).len(), 200);
}

/// The bytes of the files `lsm` wrote into every level since it opened.
fn written(lsm: &Lsm) -> u64 {
    lsm.metrics().level_written_total.iter().sum()
}

/// A clearing before an ingestion rewrites only the files that still hold keys of its intervals
/// beside others', each in its level, after dropping those that hold nothing else: what the
/// core's other ranges hold elsewhere is not read nor written. Before, every clearing compacted
/// every file of the core into the last level (lane STOR2: a range that came back to a core
/// rewrote the core's other ranges, and its ingestion waited for that).
#[test]
fn a_clearing_rewrites_only_the_files_over_its_intervals() {
    let cfg = LsmConfig { compaction_bytes_per_sec: 1 << 40, codec: Codec::None, ..small() };
    let other = GroupId(2);
    let intervals = vec![(b"k".to_vec(), b"l".to_vec())];
    let (mut disk, mut a_disk) = (MemDisk::new(), MemDisk::new());
    let mut lsm = open(&cfg, &mut disk);
    let mut index = 0;
    let mut put = |lsm: &mut Lsm, g: GroupId, k: &[u8], t: u64, v: &[u8]| {
        index += 1;
        lsm.put(g, index, k, ts(t, 0), v).unwrap();
    };
    // `other` holds most of the data, on both sides of G's `[k, l)`, all in the last level.
    for side in ["a", "m"] {
        for i in 0..3000u64 {
            put(&mut lsm, other, format!("{side}{i:05}").as_bytes(), 5, &[b'o'; 200]);
        }
    }
    for i in 0..200u64 {
        put(&mut lsm, G, &key(i), 10, &[b'v'; 200]);
    }
    lsm.compact_all();
    lsm.run_io(&mut disk, Nanos::ZERO);
    // Newer writes of both ranges in level 0.
    for i in 0..20u64 {
        put(&mut lsm, G, &key(i), 20, b"newer");
        put(&mut lsm, other, format!("z{i:05}").as_bytes(), 20, b"z");
    }
    lsm.flush();
    lsm.run_io(&mut disk, Nanos::ZERO);
    let before = lsm.metrics();
    assert!(before.level_files[0] >= 1 && before.files > 10, "{before:?}");
    let total: u64 = before.level_bytes.iter().sum();
    let written_before = written(&lsm);
    let id = lsm.clear_range(G, intervals.clone());
    assert_eq!(lsm.run_io(&mut disk, Nanos::ZERO).cleared, vec![id]);
    let rewritten = written(&lsm) - written_before;
    assert!(rewritten * 4 < total, "{rewritten} bytes rewritten of {total}");
    let reads = |lsm: &mut Lsm, disk: &mut MemDisk, from: &[u8], to: &[u8]| {
        let v = lsm.view();
        scan(lsm, disk, &v, from, to, ts(99, 0)).len()
    };
    assert_eq!(reads(&mut lsm, &mut disk, b"k", b"l"), 0, "the range's keys are gone");
    for (from, to, n) in [(b"a", b"b", 3000), (b"m", b"n", 3000), (b"z", b"{", 20)] {
        assert_eq!(reads(&mut lsm, &mut disk, from, to), n, "{:?}", from);
    }
    // Its snapshot goes in, and reads the same after a restart.
    let mut a = open(&cfg, &mut a_disk);
    for i in 0..100u64 {
        a.put(G, i + 1, &key(i), ts(50, 0), b"back").unwrap();
    }
    let files = export(&mut a, &mut a_disk, b"k", b"l", ts(99, 0));
    let files = send(&files, &mut a_disk, &mut disk);
    let id = lsm.ingest_range(files, intervals, (G, 100));
    assert_eq!(lsm.run_io(&mut disk, Nanos::ZERO).ingested, vec![(id, Ok(()))]);
    drop(lsm);
    let mut lsm = open(&cfg, &mut disk);
    assert_eq!(reads(&mut lsm, &mut disk, b"k", b"l"), 100);
    assert_eq!(reads(&mut lsm, &mut disk, b"a", b"n"), 6100);
}

/// Clearings asked for together share their steps: the files of level 0 that reach into any of
/// their intervals are written again once for all of them. Ranges that come back to a core one
/// after another each cleared on its own, and each wrote level 0 again (lane STOR2: 98 to 127
/// clearings in a run of `tables_made_in_a_row`, the ingestions behind them waiting up to 40 s).
#[test]
fn clearings_asked_together_rewrite_level_zero_once() {
    let cfg = LsmConfig { compaction_bytes_per_sec: 1 << 40, codec: Codec::None, ..small() };
    let mut disk = MemDisk::new();
    let mut lsm = open(&cfg, &mut disk);
    let interval = |g: u64| (format!("r{g:02}-").into_bytes(), format!("r{g:02}.").into_bytes());
    // Eleven ranges side by side, twice over, in two files of level 0 that span them all.
    for round in 0..2u64 {
        for g in 1..=11u64 {
            for i in 0..200u64 {
                let k = format!("r{g:02}-{i:04}");
                lsm.put(
                    GroupId(g),
                    round * 200 + i + 1,
                    k.as_bytes(),
                    ts(10 + round, 0),
                    &[b'v'; 100],
                )
                .unwrap();
            }
        }
        lsm.flush();
        lsm.run_io(&mut disk, Nanos::ZERO);
    }
    let before = written(&lsm);
    let one = lsm.clear_range(GroupId(1), vec![interval(1)]);
    assert_eq!(lsm.run_io(&mut disk, Nanos::ZERO).cleared, vec![one]);
    let alone = written(&lsm) - before;
    let before = written(&lsm);
    let ids: Vec<u64> = (2..=11).map(|g| lsm.clear_range(GroupId(g), vec![interval(g)])).collect();
    let mut cleared = lsm.run_io(&mut disk, Nanos::ZERO).cleared;
    cleared.sort_unstable();
    assert_eq!(cleared, ids);
    let together = written(&lsm) - before;
    assert!(together < 3 * alone, "ten clearings wrote {together} bytes, one {alone}");
    let v = lsm.view();
    assert_eq!(scan(&mut lsm, &mut disk, &v, b"r", b"s", ts(99, 0)).len(), 0);
}

/// Clearings asked together write each file of a level below 0 again once, however many of their
/// intervals its keys reach (lane STOR4: with the clearings asked as soon as Group 0 moved ranges to
/// a core, they joined by the tens, a level's files were written again once per interval, and a
/// clearing took up to 2,000 disk operations and 48 s).
#[test]
fn clearings_asked_together_rewrite_each_file_of_a_level_once() {
    let cfg = LsmConfig { compaction_bytes_per_sec: 1 << 40, codec: Codec::None, ..small() };
    let mut disk = MemDisk::new();
    let mut lsm = open(&cfg, &mut disk);
    let interval = |g: u64| (format!("r{g:02}-").into_bytes(), format!("r{g:02}.").into_bytes());
    // Thirty ranges side by side, each a few keys: every file of level 1 holds keys of several.
    for g in 1..=30u64 {
        for i in 0..40u64 {
            let k = format!("r{g:02}-{i:04}");
            lsm.put(GroupId(g), i + 1, k.as_bytes(), ts(10, 0), &[b'v'; 100]).unwrap();
        }
    }
    lsm.flush();
    lsm.run_io(&mut disk, Nanos::ZERO);
    lsm.compact_all();
    lsm.run_io(&mut disk, Nanos::ZERO);
    assert_eq!(lsm.metrics().level_files[0], 0, "everything is below level 0");
    let files: usize = lsm.metrics().level_files.iter().sum();
    assert!(files > 1, "{files} files");
    // The bytes of the files below level 0 now: one pass over them writes at most that.
    let held: u64 = lsm.metrics().level_bytes.iter().sum();
    let per_level = lsm.metrics().level_written_total;
    // Every other range is cleared: each file keeps the keys of the ranges between them.
    let ids: Vec<u64> =
        (1..=15).map(|g| lsm.clear_range(GroupId(2 * g), vec![interval(2 * g)])).collect();
    let mut cleared = Vec::new();
    for _ in 0..100 {
        cleared.extend(lsm.run_io(&mut disk, Nanos::ZERO).cleared);
    }
    cleared.sort_unstable();
    assert_eq!(cleared, ids);
    // In the last level, where every file is: level 0 and 1 take the flushes of the clearings'
    // tombstones, a file each.
    let last = per_level.len() - 1;
    let together = lsm.metrics().level_written_total[last] - per_level[last];
    assert!(together <= held, "fifteen clearings wrote {together} bytes, the files hold {held}");
    let v = lsm.view();
    assert_eq!(scan(&mut lsm, &mut disk, &v, b"r", b"s", ts(99, 0)).len(), 15 * 40);
}

/// A clearing before an ingestion ends while exports of other ranges keep coming: the files it
/// rewrites are few, and it goes before them, while a compaction of everything ran only once no
/// request was queued, and an export set it aside (lane STOR: an ingestion over data the core
/// still held waited up to 227 s while the core's ranges were cut and moved).
#[test]
fn a_clearing_ends_while_exports_keep_coming() {
    let cfg = LsmConfig { compaction_bytes_per_sec: 1 << 40, codec: Codec::None, ..small() };
    let mut disk = MemDisk::new();
    let mut lsm = two_ranges(&cfg, &mut disk);
    let id = lsm.clear_range(G, vec![(b"k".to_vec(), b"l".to_vec())]);
    let mut ended = None;
    for i in 0..5_000u64 {
        let k = format!("x{i:06}");
        lsm.put(GroupId(100 + i), 1, k.as_bytes(), ts(40, 0), b"v").unwrap();
        let end = format!("{k}z");
        lsm.export(k.as_bytes(), end.as_bytes(), ts(50, 0), format!("e-{i}").into());
        let polled = lsm.poll_io_step(Nanos::ZERO);
        let mut cleared = lsm.take_completions().cleared;
        if let teseladb_lsm::Polled::Op(op) = polled {
            cleared.extend(lsm.on_io_done(disk.execute(op), Nanos::ZERO).cleared);
        }
        if cleared.contains(&id) {
            ended = Some(i);
            break;
        }
    }
    // Each step is one disk operation: 114 with the steps of the clearing, 1,124 before them.
    assert!(ended.is_some_and(|i| i < 200), "the clearing ended at step {ended:?}");
    let v = lsm.view();
    assert_eq!(scan(&mut lsm, &mut disk, &v, b"k", b"l", ts(99, 0)).len(), 0);
    assert_eq!(scan(&mut lsm, &mut disk, &v, b"a", b"b", ts(99, 0)).len(), 200);
}

/// What a drop leaves over a range's keys is told without a read: an ingestion there would be refused until a
/// clearing empties them, and whoever ingests asks for that clearing first.
#[test]
fn an_ingestion_over_what_a_drop_left_is_told_refused_until_a_clearing() {
    let cfg = LsmConfig { compaction_bytes_per_sec: 1 << 40, codec: Codec::None, ..small() };
    let mut disk = MemDisk::new();
    let mut lsm = two_ranges(&cfg, &mut disk);
    let keys = vec![(b"k".to_vec(), b"l".to_vec())];
    let elsewhere = [(b"x".to_vec(), b"y".to_vec())];
    assert!(!lsm.ingest_refused(&elsewhere), "no copy of those keys was ever here");
    lsm.drop_range(G, keys.clone());
    lsm.run_io(&mut disk, Nanos::ZERO);
    assert!(lsm.ingest_refused(&keys), "the drop's tombstone is in the memtable");
    lsm.flush();
    lsm.run_io(&mut disk, Nanos::ZERO);
    assert!(lsm.ingest_refused(&keys), "and then in a file");
    assert!(!lsm.ingest_refused(&elsewhere));
    let id = lsm.clear_range(G, keys.clone());
    let mut cleared = false;
    for _ in 0..100 {
        cleared |= lsm.run_io(&mut disk, Nanos::ZERO).cleared.contains(&id);
    }
    assert!(cleared, "the clearing ended");
    assert!(!lsm.ingest_refused(&keys), "nothing is left of the keys once cleared");
    assert_eq!(ingest(&mut lsm, &mut disk, Vec::new(), b"k", b"l"), Ok(()));
}

/// An ingestion of other keys goes before the steps of a clearing under way: the range it brings serves nothing
/// until it is in (lane STOR4: ingestions waited up to 11 s behind the steps of clearings for other ranges).
#[test]
fn an_ingestion_of_other_keys_does_not_wait_for_a_clearing_under_way() {
    let cfg = LsmConfig { compaction_bytes_per_sec: 1 << 40, codec: Codec::None, ..small() };
    let mut disk = MemDisk::new();
    let mut lsm = two_ranges(&cfg, &mut disk);
    let cleared = lsm.clear_range(G, vec![(b"k".to_vec(), b"l".to_vec())]);
    // The clearing's reset goes first, then its steps wait for the flush of its tombstones.
    let mut order = Vec::new();
    let mut ingested = None;
    for _ in 0..10_000 {
        if ingested.is_none() && lsm.queued() == (0, 0, 0) {
            ingested = Some(lsm.ingest(Vec::new(), b"x", b"y"));
        }
        let polled = lsm.poll_io_step(Nanos::ZERO);
        let mut done = lsm.take_completions();
        if let teseladb_lsm::Polled::Op(op) = polled {
            let c = lsm.on_io_done(disk.execute(op), Nanos::ZERO);
            done.cleared.extend(c.cleared);
            done.ingested.extend(c.ingested);
        }
        order.extend(done.cleared.into_iter().filter(|id| *id == cleared));
        order
            .extend(done.ingested.into_iter().map(|(id, _)| id).filter(|id| Some(*id) == ingested));
        if order.len() == 2 {
            break;
        }
    }
    assert_eq!(order, [ingested.expect("asked"), cleared], "the order in which they ended");
}

#[test]
fn a_range_that_comes_back_after_a_drop_is_seen_whole_at_the_newest_mark() {
    // A clearing's tombstones lie at the newest mark (`CLEARED`), so a read at that mark, as the
    // ranges' readers of "the newest version" do (the recount of the counts, the local keys), does
    // not see what they cover. A drop leaves them until an ordinary compaction collects them; a
    // range that comes back to the core before that must not land under them. The ingestion
    // refuses an interval a tombstone covers, the embedder clears it (which compacts the
    // tombstones away), and then everything that comes in, and every write after it, shows at
    // the newest mark.
    let newest = Hlc { physical: u64::MAX, logical: u32::MAX };
    let cfg = LsmConfig { compaction_bytes_per_sec: 1 << 40, codec: Codec::None, ..small() };
    let intervals = vec![(b"k".to_vec(), b"l".to_vec())];
    let (mut disk, mut a_disk) = (MemDisk::new(), MemDisk::new());
    let mut lsm = two_ranges(&cfg, &mut disk);
    let id = lsm.drop_range(G, intervals.clone());
    assert_eq!(lsm.run_io(&mut disk, Nanos::ZERO).cleared, vec![id]);
    let v = lsm.view();
    assert_eq!(scan(&mut lsm, &mut disk, &v, b"k", b"l", newest).len(), 0, "dropped");
    // The range comes back with other data.
    let mut a = open(&cfg, &mut a_disk);
    for i in 0..100u64 {
        a.put(G, i + 1, &key(i), ts(50, 0), b"back").unwrap();
    }
    let files = export(&mut a, &mut a_disk, b"k", b"l", ts(99, 0));
    let files = send(&files, &mut a_disk, &mut disk);
    let id = lsm.ingest_range(files.clone(), intervals.clone(), (G, 100));
    assert_eq!(
        lsm.run_io(&mut disk, Nanos::ZERO).ingested,
        vec![(id, Err(LsmError::IngestOverlap))],
        "the drop's tombstones still cover the interval"
    );
    let id = lsm.clear_range(G, intervals.clone());
    assert_eq!(lsm.run_io(&mut disk, Nanos::ZERO).cleared, vec![id]);
    let id = lsm.ingest_range(files, intervals, (G, 100));
    assert_eq!(lsm.run_io(&mut disk, Nanos::ZERO).ingested, vec![(id, Ok(()))]);
    lsm.put(G, 101, &key(5), ts(60, 0), b"after").unwrap();
    let v = lsm.view();
    assert_eq!(scan(&mut lsm, &mut disk, &v, b"k", b"l", newest).len(), 100);
    assert_eq!(get(&mut lsm, &mut disk, &v, &key(5), newest).map(|r| r.3), Some(b"after".to_vec()));
    assert_eq!(get(&mut lsm, &mut disk, &v, &key(6), newest).map(|r| r.3), Some(b"back".to_vec()));
    // The other range kept its data.
    assert_eq!(scan(&mut lsm, &mut disk, &v, b"a", b"b", newest).len(), 200);
}

/// Large documents in value files (FR-034): an export to another node writes each value with its
/// key, so its files travel alone; the receiving LSM puts them in value files of its own when it
/// compacts them.
#[test]
fn an_export_writes_the_values_of_value_files_with_their_keys() {
    let cfg = LsmConfig { compaction_bytes_per_sec: 1 << 40, ..small() };
    let mut disk = MemDisk::new();
    let mut a = open(&cfg, &mut disk);
    let doc = |i: u64| {
        let mut d = vec![(i % 251) as u8; 6_000 + i as usize * 100];
        d[0] = teseladb_lsm::DOCUMENT_VALUE;
        d
    };
    for i in 0..40 {
        a.put(G, i + 1, &key(i), ts(10, 0), &doc(i)).unwrap();
    }
    a.flush();
    a.run_io(&mut disk, Nanos::ZERO);
    assert!(a.metrics().value_files > 0);
    let files = export(&mut a, &mut disk, &key(0), &key(40), ts(20, 0));
    assert!(files.iter().all(|f| f.values.is_empty() && f.group == 0));
    let mut other = MemDisk::new();
    let sent = send(&files, &mut disk, &mut other);
    let mut b = open(&cfg, &mut other);
    ingest(&mut b, &mut other, sent, &key(0), &key(40)).unwrap();
    assert_eq!(b.metrics().value_files, 0);
    let id = b.compact_now();
    assert_eq!(b.run_io(&mut other, Nanos::ZERO).compacted, vec![id]);
    assert!(b.metrics().value_files > 0);
    let v = b.view();
    for i in 0..40 {
        let got = get(&mut b, &mut other, &v, &key(i), ts(20, 0)).expect("the document");
        assert!(got.3 == doc(i), "document {i}");
    }
}

/// A stored document of about 300 bytes at `version`, which changes in two places from one
/// version to the next: its old versions go to the history file as deltas (FR-035).
fn versioned_doc(i: u64, version: u64) -> Vec<u8> {
    let mut d: Vec<u8> = (0..300u64).map(|b| ((b * 7 + i) % 251) as u8).collect();
    d[0] = teseladb_lsm::DOCUMENT_VALUE;
    d[40..48].copy_from_slice(&version.to_le_bytes());
    d[200..208].copy_from_slice(&(version * 31).to_le_bytes());
    d
}

/// FR-035: an export of part of the keys passes over the versions outside its interval without
/// their bases. The old versions of a key past its end, or before its start, are deltas against
/// versions the export never reads, and the export still finishes; inside it every version
/// travels whole and reads the same after the ingestion.
#[test]
fn an_export_of_part_of_the_keys_passes_over_the_deltas_outside_it() {
    let mut disk = MemDisk::new();
    let mut a = open(&small(), &mut disk);
    let mut index = 0;
    for version in 1..=4u64 {
        for i in 0..300 {
            index += 1;
            a.put(G, index, &key(i), ts(10 * version, 0), &versioned_doc(i, version)).unwrap();
        }
    }
    a.flush();
    a.run_io(&mut disk, Nanos::ZERO);
    assert!(a.metrics().history_files >= 1, "{:?}", a.metrics());
    let files = export(&mut a, &mut disk, &key(100), &key(200), ts(50, 0));
    let mut other = MemDisk::new();
    let sent = send(&files, &mut disk, &mut other);
    let mut b = open(&small(), &mut other);
    ingest(&mut b, &mut other, sent, &key(100), &key(200)).unwrap();
    let (va, vb) = (a.view(), b.view());
    for version in 1..=4u64 {
        let read = ts(10 * version, 0);
        let left = scan(&mut a, &mut disk, &va, &key(100), &key(200), read);
        let right = scan(&mut b, &mut other, &vb, b"", b"z", read);
        assert_eq!(right.len(), 100, "at {read:?}");
        assert!(left == right, "at {read:?}");
        assert!(
            right.iter().enumerate().all(|(i, r)| r.3 == versioned_doc(100 + i as u64, version))
        );
    }
}

/// The data of a range's snapshot says which entry it reaches (007 FR-039): an export of one of
/// its intervals reports the range's flushed index when it takes its files, which holds the
/// entries the range wrote after asking for it if a memtable that holds them froze meanwhile.
#[test]
fn an_export_of_a_range_reports_the_last_entry_its_files_hold() {
    let mut disk = MemDisk::new();
    let mut lsm = open(&small(), &mut disk);
    let entry = |lsm: &mut Lsm, i: u64| {
        let k = key(i);
        let w = [teseladb_lsm::EntryWrite { key: &k, kind: Kind::Put, value: b"v" }];
        lsm.write_entry(G, i, ts(i, 0), &w).unwrap();
    };
    for i in 1..=3 {
        entry(&mut lsm, i);
    }
    let (start, end) = (key(0), key(100));
    let id = lsm.export_for(G, (&start, &end), ts(u64::MAX, u32::MAX), "export".into());
    // Entry 4 is written and its memtable frozen before the export takes its files: they hold it.
    entry(&mut lsm, 4);
    lsm.flush();
    let done = lsm.run_io(&mut disk, Nanos::ZERO);
    assert_eq!(done.exported_flushed, vec![(id, 4)]);
    let (got, files) = done.exported.into_iter().next().expect("the export finished");
    assert_eq!(got, id);
    let mut other = MemDisk::new();
    let sent = send(&files, &mut disk, &mut other);
    let mut b = open(&small(), &mut other);
    ingest(&mut b, &mut other, sent, &key(0), &key(100)).unwrap();
    let vb = b.view();
    let rows = scan(&mut b, &mut other, &vb, &key(0), &key(100), ts(u64::MAX, 0));
    assert_eq!(
        rows.iter().map(|r| r.0.clone()).collect::<Vec<_>>(),
        (1..=4).map(key).collect::<Vec<_>>()
    );
    // An export of no range reports nothing.
    lsm.export(&key(0), &key(100), ts(9, 0), "plain".into());
    let done = lsm.run_io(&mut disk, Nanos::ZERO);
    assert!(done.exported_flushed.is_empty());
}

#[test]
fn a_file_ref_names_each_of_its_files_once() {
    let p = |s: &str| std::path::PathBuf::from(s);
    let written = FileRef::new(p("x/9.sst"), 10);
    assert_eq!(written.paths().collect::<Vec<_>>(), [&p("x/9.sst")]);
    // A linked file with a history file whose value files it shares in part.
    let linked = FileRef {
        history: Some((p("x/4.sst"), 7)),
        values: vec![(p("x/6.val"), 3), (p("x/5.val"), 2)],
        history_values: vec![(p("x/5.val"), 2), (p("x/8.val"), 1)],
        ..FileRef::new(p("x/3.sst"), 20)
    };
    let names: Vec<_> = linked.paths().cloned().collect();
    assert_eq!(names, [p("x/3.sst"), p("x/4.sst"), p("x/5.val"), p("x/6.val"), p("x/8.val")]);
}

/// The mark a value of [`an_export_takes_what_was_written_late_and_counts_from_before`] counts from: its first byte, when
/// it is not 0.
fn counts_from(value: &[u8]) -> Option<Hlc> {
    value.first().filter(|b| **b != 0).map(|b| ts(u64::from(*b), 0))
}

/// 039 FR-006: the record of a transaction that commits at 20 is written at 21, and an export at 20 takes it, whether it
/// is in memory or in a file. It takes nothing else written past its mark.
#[test]
fn an_export_takes_what_was_written_late_and_counts_from_before() {
    for flushed in [false, true] {
        let mut disk = MemDisk::new();
        let mut lsm = open(&small(), &mut disk);
        let mut index = 0;
        let mut put = |lsm: &mut Lsm, k: &[u8], at: u64, value: &[u8]| {
            index += 1;
            lsm.put(G, index, k, ts(at, 0), value).unwrap();
        };
        // Pending at 10 and written again at 21: it counts from 20, from 21 or from no other mark.
        for (key, late) in [(b"a", 20), (b"b", 21), (b"c", 0)] {
            put(&mut lsm, key, 10, &[0, 1]);
            put(&mut lsm, key, 21, &[late, 2]);
        }
        // Only there past the mark, and one that went away past it.
        put(&mut lsm, b"d", 21, &[19, 2]);
        put(&mut lsm, b"e", 15, &[15, 2]);
        lsm.delete(G, 100, b"e", ts(30, 0)).unwrap();
        if flushed {
            lsm.flush();
            lsm.run_io(&mut disk, Nanos::ZERO);
        }

        let id = lsm.export_late((b"a", b"z"), ts(20, 0), counts_from, "late".into());
        let done = lsm.run_io(&mut disk, Nanos::ZERO);
        let (got, files) = done.exported.into_iter().next().expect("the export finished");
        assert_eq!(got, id);

        let mut other_disk = MemDisk::new();
        let mut other = open(&small(), &mut other_disk);
        let sent = send(&files, &mut disk, &mut other_disk);
        assert_eq!(ingest(&mut other, &mut other_disk, sent, b"a", b"z"), Ok(()));
        let view = other.view();
        let read = |lsm: &mut Lsm, disk: &mut MemDisk, key: &[u8]| {
            get(lsm, disk, &view, key, ts(100, 0)).map(|(_, at, _, value)| (at.physical, value))
        };
        let expected: [(&[u8], u64, [u8; 2]); 5] = [
            (b"a", 21, [20, 2]),
            (b"b", 10, [0, 1]),
            (b"c", 10, [0, 1]),
            (b"d", 21, [19, 2]),
            (b"e", 15, [15, 2]),
        ];
        for (key, at, value) in expected {
            let found = read(&mut other, &mut other_disk, key);
            assert_eq!(found, Some((at, value.to_vec())), "{key:?}, flushed: {flushed}");
        }
    }
}
