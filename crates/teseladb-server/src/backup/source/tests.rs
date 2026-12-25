use std::cell::RefCell;
use std::rc::Rc;

use teseladb_lsm::LsmConfig;
use teseladb_multiraft::{CoreConfig, GroupDesc, NodeClock};
use teseladb_raftlog::{CoreStore, Disk, IoErrno, MemDisk, StorageConfig};
use teseladb_range::sm::RangeSm;

use super::*;

const ME: NodeId = NodeId(1);
const G: GroupId = GroupId(7);
const AT: Hlc = Hlc { physical: 10, logical: 0 };
const NOW: (Nanos, u64) = (Nanos::ZERO, 0);

struct World {
    core: MultiRaftCore<CoreSm>,
    host: RangeHost,
    lsm: Rc<RefCell<Lsm>>,
    disk: MemDisk,
    b: Backups,
}

fn rows() -> Interval {
    (ROWS.0.to_vec(), ROWS.1.to_vec())
}

/// A core with range [`G`] of the rows, which this node does not lead, and its backups.
fn world() -> World {
    let mut disk = MemDisk::new();
    let (store, _) = CoreStore::recover(&StorageConfig::default(), 0, &mut disk).unwrap();
    let mut core = MultiRaftCore::new(CoreConfig::new(ME, 0), store, 1);
    let lcfg = LsmConfig { dir: "lsm".into(), ..LsmConfig::default() };
    let lsm = Rc::new(RefCell::new(Lsm::recover(&lcfg, &mut disk).unwrap().0));
    let (s, e) = (ROWS.0.to_vec(), ROWS.1.to_vec());
    let sm = RangeSm::open(G, s.clone(), e.clone(), lsm.clone(), &mut disk).unwrap();
    let desc = GroupDesc { group: G, voters: vec![ME, NodeId(2)], learners: vec![] };
    core.create_group(desc, CoreSm::Range(sm)).unwrap();
    let mut host = RangeHost::new(lsm.clone(), NodeClock::for_node(ME));
    host.add_range(G, s, e);
    World { core, host, lsm, disk, b: Backups::new("b".into(), 1) }
}

impl World {
    /// Runs the operations of the disk, as `done` says each one ends.
    fn run(&mut self, mut done: impl FnMut(&mut MemDisk, IoOp) -> IoDone) -> usize {
        let mut n = 0;
        while let Some(op) = self.b.poll_io() {
            let done = done(&mut self.disk, op);
            self.b.on_io_done(&self.core, &mut self.lsm.borrow_mut(), done);
            n += 1;
        }
        n
    }

    /// The answer to `r` for range `g`, once the disk did what it takes.
    fn ask_of(&mut self, g: GroupId, r: RemoteReq) -> Answer {
        self.b.request((&mut self.core, &mut self.host), 1, (g, r), NOW);
        self.run(|disk, op| disk.execute(op));
        self.b.take_replies().pop().expect("an answer").1
    }

    fn ask(&mut self, r: RemoteReq) -> Answer {
        self.ask_of(G, r)
    }

    fn fetch(&mut self, file: u32, offset: u64) -> Option<Answer> {
        self.fetch_of(rows(), file, offset)
    }

    fn fetch_of(&mut self, interval: Interval, file: u32, offset: u64) -> Option<Answer> {
        self.b.fetch((&mut self.core, &mut self.host), 1, (G, AT), (file, offset), interval, NOW)
    }

    fn ingesting(&self) -> &Ingestion {
        match self.b.restores.get(&G) {
            Some(Restore::Ingesting(i)) => i,
            _ => panic!("not ingesting"),
        }
    }
}

fn piece(file: u32, offset: u64, data: &[u8]) -> RemoteReq {
    RemoteReq::RestorePiece { file, offset, data: data.to_vec() }
}

fn ingest(files: u32) -> RemoteReq {
    RemoteReq::RestoreIngest { files }
}

const GOES_ON: Answer = Ok(RemoteReply::Restored { done: false });

fn held(ready: bool, sizes: &[u64]) -> Answer {
    Ok(RemoteReply::Piece { ready, sizes: sizes.to_vec(), data: Vec::new() })
}

fn says(r: &Answer, text: &str) -> bool {
    matches!(r, Err(RangeError::Mutation(m)) if m.0.contains(text))
}

fn export(state: ExportState) -> Export {
    let interval = (ROWS.0.to_vec(), ROWS.1.to_vec());
    Export { serial: 1, interval, state, touched: Nanos::ZERO }
}

fn exporting(ids: &[u64]) -> ExportState {
    ExportState::Exporting { pending: ids.to_vec(), done: Vec::new() }
}

#[test]
fn a_backup_copies_the_records_the_weights_and_the_rows() {
    use teseladb_keys::space::{EMBEDDING_WEIGHTS, KeyBuilder};
    // The first range of a cluster has the documents of before, which stay out.
    assert_eq!(backed_up(&[1], &ROWS.0), (RECORDS.to_vec(), WEIGHTS.to_vec()));
    assert_eq!(backed_up(&[2, 5], &[2, 9]), (vec![2, 5], vec![2, 9]));
    assert_eq!(backed_up(&ROWS.0, &[]), (ROWS.0.to_vec(), ROWS.1.to_vec()));
    assert_eq!(backed_up(&[6, 5], &[6, 9]), (vec![6, 5], vec![6, 9]));
    let (s, e) = backed_up(&[1], &[]);
    let weights = KeyBuilder::system(0, EMBEDDING_WEIGHTS, b"acme/m\x00\x01");
    assert!(s.as_slice() <= weights.as_bytes() && weights.as_bytes() < e.as_slice());
    let other = KeyBuilder::system(0, EMBEDDING_WEIGHTS + 1, b"");
    assert!(other.as_bytes() >= e.as_slice(), "another table belongs to the cluster");
    // A range with nothing of a backup has an interval without keys.
    let (s, e) = backed_up(&[3, 1], &[5]);
    assert!(s >= e);
}

#[test]
fn a_backup_needs_the_leader_and_a_restore_any_replica_of_a_range_here() {
    let mut w = world();
    let fetch = RemoteReq::BackupFetch { at: AT, interval: rows(), file: 0, offset: 0 };
    assert!(matches!(w.ask(fetch), Err(RangeError::NotLeader { .. })));
    let elsewhere = w.ask_of(GroupId(99), piece(0, 0, b"x"));
    assert!(matches!(elsewhere, Err(RangeError::NotLeader { .. })));
    // Not a backup's request at all.
    let live = RemoteReq::DocCount { tenant: 0, collection: 0, span: None };
    assert!(matches!(w.ask(live), Err(RangeError::NotLeader { .. })));
    assert!(w.b.take_replies().is_empty());
}

#[test]
fn the_files_of_a_restore_go_to_the_disk_as_they_come() {
    let mut w = world();
    assert_eq!(w.ask(RemoteReq::RestoreHeld), held(false, &[]));
    assert!(w.ask(ingest(1)).is_err(), "nothing came");
    assert!(w.ask(piece(0, 3, b"x")).is_err(), "not the first of a restore");
    assert_eq!(w.ask(piece(0, 0, b"ab")), GOES_ON);
    assert!(w.ask(piece(0, 5, b"x")).is_err(), "out of order");
    assert!(w.ask(piece(2, 0, b"x")).is_err(), "a file is missing before it");
    assert_eq!(w.ask(piece(0, 2, b"cd")), GOES_ON);
    assert_eq!(w.ask(piece(1, 0, b"")), GOES_ON, "a file without bytes is one");
    assert_eq!(w.ask(piece(2, 0, b"efg")), GOES_ON);
    assert_eq!(w.ask(RemoteReq::RestoreHeld), held(false, &[4, 0, 3]));
    let Some(Restore::Staging(s)) = w.b.restores.get(&G) else { panic!("staging") };
    let paths: Vec<PathBuf> = s.files.iter().map(|f| f.path.clone()).collect();
    assert_eq!(w.disk.read_all(&paths[0]).unwrap(), b"abcd");
    assert_eq!(w.disk.read_all(&paths[2]).unwrap(), b"efg");
    assert!(w.ask(ingest(2)).is_err(), "three came");
    assert_eq!(w.ask(ingest(3)), GOES_ON);
    let i = w.ingesting();
    assert_eq!(i.refs.iter().map(|f| f.size).collect::<Vec<_>>(), [4, 0, 3]);
    assert_eq!(i.interval, (ROWS.0.to_vec(), ROWS.1.to_vec()));
    assert_eq!(w.ask(RemoteReq::RestoreHeld), held(false, &[4, 0, 3]));
    assert!(w.ask(piece(3, 0, b"x")).is_err(), "no more files now");
}

#[test]
fn a_piece_is_answered_once_it_is_written() {
    let mut w = world();
    w.b.request((&mut w.core, &mut w.host), 5, (G, piece(0, 0, b"ab")), NOW);
    assert!(w.b.take_replies().is_empty());
    w.run(|disk, op| disk.execute(op));
    assert_eq!(w.b.take_replies(), [(5, GOES_ON)]);
}

#[test]
fn a_write_that_fails_ends_the_restore_and_the_first_piece_starts_another() {
    let mut w = world();
    assert_eq!(w.ask(piece(0, 0, b"ab")), GOES_ON);
    w.b.request((&mut w.core, &mut w.host), 5, (G, piece(0, 2, b"cd")), NOW);
    w.run(|disk, op| match op {
        IoOp::WriteAt { .. } => IoDone::Err { op, errno: IoErrno::NoSpace },
        op => disk.execute(op),
    });
    assert!(says(&w.b.take_replies()[0].1, "not written"));
    assert!(says(&w.ask(ingest(1)), "writing"));
    assert_eq!(w.ask(RemoteReq::RestoreHeld), held(false, &[]));
    assert_eq!(w.ask(piece(0, 0, b"ab")), GOES_ON);
    // Another one takes the place of one that was cut, whose files go.
    let Some(Restore::Staging(s)) = w.b.restores.get(&G) else { panic!("staging") };
    let (old, serial) = (s.files[0].path.clone(), s.serial);
    assert_eq!(w.ask(piece(0, 0, b"xyz")), GOES_ON);
    assert_eq!(w.ask(RemoteReq::RestoreHeld), held(false, &[3]));
    assert!(w.disk.read_all(&old).is_err(), "the file of the cut one went");
    // What ends of the old one counts for nothing.
    assert!(!w.b.written(&w.core, &mut w.lsm.borrow_mut(), (G, serial), false));
    assert_eq!(w.ask(RemoteReq::RestoreHeld), held(false, &[3]));
}

#[test]
fn an_interval_with_data_is_cleared_once() {
    let mut w = world();
    assert_eq!(w.ask(piece(0, 0, b"no sst")), GOES_ON);
    assert_eq!(w.ask(ingest(1)), GOES_ON);
    let id = w.ingesting().id;
    let overlap = || Err(LsmError::IngestOverlap);
    let lsm = w.lsm.clone();
    assert_eq!(w.b.on_ingested(&mut lsm.borrow_mut(), id, overlap()), Ok(None));
    let Some(Restore::Clearing { id, .. }) = w.b.restores.get(&G) else { panic!("clearing") };
    let id = *id;
    assert_eq!(w.ask(ingest(1)), GOES_ON);
    assert_eq!(w.ask(RemoteReq::RestoreHeld), held(false, &[6]));
    assert!(!w.b.on_cleared(&mut lsm.borrow_mut(), id + 1));
    assert!(w.b.on_cleared(&mut lsm.borrow_mut(), id));
    assert!(w.ingesting().cleared);
    let id = w.ingesting().id;
    assert_eq!(w.b.on_ingested(&mut lsm.borrow_mut(), id, overlap()), Ok(None));
    assert!(says(&w.ask(ingest(1)), "not empty"));
}

#[test]
fn an_ingestion_ends_the_restore_well_or_with_its_error() {
    let mut w = world();
    let lsm = w.lsm.clone();
    let ingestion = |id| {
        let refs = vec![FileRef::new("r/a.sst".into(), 1)];
        let interval = (ROWS.0.to_vec(), ROWS.1.to_vec());
        Restore::Ingesting(Ingestion { id, refs, interval, cleared: false })
    };
    w.b.restores.insert(G, ingestion(5));
    assert_eq!(w.b.on_ingested(&mut lsm.borrow_mut(), 77, Ok(())), Err(Ok(())), "of another");
    assert_eq!(w.b.on_ingested(&mut lsm.borrow_mut(), 5, Err(LsmError::ReadOnly)), Ok(None));
    assert!(says(&w.ask(ingest(1)), "failed"));
    w.b.restores.insert(G, ingestion(6));
    assert_eq!(w.b.on_ingested(&mut lsm.borrow_mut(), 6, Ok(())), Ok(Some(G)));
    assert_eq!(w.ask(ingest(1)), Ok(RemoteReply::Restored { done: true }));
    assert_eq!(w.ask(RemoteReq::RestoreHeld), held(true, &[]));
}

#[test]
fn a_range_that_left_the_core_ends_its_restore() {
    let mut w = world();
    let gone = GroupId(99);
    let files = vec![FileRef::new("r/a.sst".into(), 1)];
    let s = Staging { serial: 4, dir: "r".into(), files, open: None, left: 1, whole: true };
    w.b.restores.insert(gone, Restore::Staging(s));
    assert!(!w.b.written(&w.core, &mut w.lsm.borrow_mut(), (gone, 4), true));
    assert!(matches!(w.b.restores.get(&gone), Some(Restore::Done(Err(_)))));
}

#[test]
fn the_records_are_exported_apart_with_those_written_late() {
    let mut w = world();
    let lsm = w.lsm.clone();
    let records = || (RECORDS.to_vec(), WEIGHTS.to_vec());
    let of_records = Export { interval: records(), ..export(ExportState::Barrier(3)) };
    w.b.exports.insert((G, AT), of_records);
    let ok = Ok(Reply::Rows(Box::new(teseladb_range::rows::RowReply::Fresh)));
    assert!(!w.b.on_host_reply(&mut lsm.borrow_mut(), 4, &ok), "of another read");
    assert!(w.b.on_host_reply(&mut lsm.borrow_mut(), 3, &ok));
    let pending = match &w.b.exports[&(G, AT)].state {
        ExportState::Exporting { pending, .. } => pending.clone(),
        _ => panic!("exporting"),
    };
    assert_eq!(pending.len(), 2, "the records, and the weights");
    // Ready once both ended.
    assert_eq!(w.b.on_exported(pending[1], Vec::new()), Ok(()));
    assert_eq!(w.fetch_of(records(), 0, 0), Some(not_ready()));
    assert_eq!(w.b.on_exported(pending[0], Vec::new()), Ok(()));
    assert_eq!(w.fetch(0, 0), Some(not_ready()), "of another interval");
    assert_eq!(w.fetch_of(records(), 0, 0), Some(held(true, &[])));
    // The rows go in one.
    w.b.exports.insert((G, AT), export(ExportState::Barrier(3)));
    assert!(w.b.on_host_reply(&mut lsm.borrow_mut(), 3, &ok));
    let state = &w.b.exports[&(G, AT)].state;
    assert!(matches!(state, ExportState::Exporting { pending, .. } if pending.len() == 1));
}

#[test]
fn fetches_answer_from_the_state_of_the_export() {
    let mut w = world();
    let key = (G, AT);
    assert!(says(&w.fetch(1, 0).unwrap(), "gone"));
    assert_eq!(w.fetch(0, 0), Some(not_ready()), "the first starts the read at the mark");
    assert_eq!(w.fetch(0, 0), Some(not_ready()));
    let lsm = w.lsm.clone();
    w.b.exports.insert(key, export(ExportState::Barrier(3)));
    let old = Err(RangeError::SnapshotTooOld);
    assert!(w.b.on_host_reply(&mut lsm.borrow_mut(), 3, &old));
    assert_eq!(w.fetch(0, 0), Some(Err(RangeError::SnapshotTooOld)));
    assert!(!w.b.exports.contains_key(&key));
    let f = FileRef::new("x".into(), 4);
    w.b.exports.insert(key, export(ExportState::Ready(vec![(FileId(1), f)])));
    assert!(says(&w.fetch(3, 0).unwrap(), "no such piece"));
    assert!(says(&w.fetch(0, 4).unwrap(), "no such piece"));
    // Read from the disk: a failure leaves the export, and the last piece ends it.
    assert_eq!(w.fetch(0, 0), None);
    w.run(|_, op| IoDone::Err { op, errno: IoErrno::NoSpace });
    assert!(w.b.take_replies()[0].1.is_err());
    assert_eq!(w.fetch(0, 0), None);
    let data = || IoDone::Read { token: 1, data: Ok(Bytes::from_vec(b"abcd".to_vec())) };
    w.run(|_, op| match op {
        IoOp::ReadAt { .. } => data(),
        op => IoDone::Ok(op),
    });
    let piece = RemoteReply::Piece { ready: true, sizes: vec![4], data: b"abcd".to_vec() };
    assert_eq!(w.b.take_replies(), [(1, Ok(piece))]);
    assert!(!w.b.exports.contains_key(&key), "read whole");
}

#[test]
fn an_export_goes_when_a_file_does_not_open_or_nobody_asks_for_it() {
    let mut w = world();
    let key = (G, AT);
    let f = || FileRef::new("b/f".into(), 4);
    assert!(w.b.on_exported(9, vec![f()]).is_err(), "of another");
    w.b.exports.insert(key, export(exporting(&[9])));
    assert_eq!(w.b.on_exported(9, vec![f(), f()]), Ok(()));
    let mut opened = 0;
    w.run(|_, op| {
        opened += usize::from(matches!(op, IoOp::Open { .. }));
        match opened {
            2 => IoDone::Err { op, errno: IoErrno::NoSpace },
            _ => IoDone::Ok(op),
        }
    });
    assert!(!w.b.exports.contains_key(&key));
    // What opens or is read of an export that changed since.
    w.b.exports.insert(key, export(exporting(&[8])));
    w.b.opened(key, 1, true);
    w.b.opened(key, 2, true);
    w.b.read(3, (key, 1), (0, 0), Some(b"ab".to_vec()));
    assert!(w.b.take_replies()[0].1.is_err());
    w.b.tick(Nanos::from_secs(1));
    assert!(w.b.exports.contains_key(&key));
    w.b.tick(EXPORT_IDLE);
    assert!(!w.b.exports.contains_key(&key));
}
