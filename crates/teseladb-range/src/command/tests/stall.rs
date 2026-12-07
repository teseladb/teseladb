//! A read of derived writes whose block never comes ends after the range's rounds of I/O, as its
//! other reads of a local key do, instead of looping for ever (026 FR-071, FR-066).

use std::path::{Path, PathBuf};

use teseladb_raftlog::{Disk, IoDone, IoErrno, IoOp};

use super::*;

/// Calls past this many mean a loop that never ends.
const LOOPING: u64 = 100_000;

/// A disk that never answers a block read, and counts the rounds of I/O it sees.
struct Stalled {
    inner: MemDisk,
    calls: u64,
}

impl Disk for Stalled {
    fn list(&mut self, dir: &Path) -> Result<Vec<PathBuf>, IoErrno> {
        self.inner.list(dir)
    }

    fn read_all(&mut self, path: &Path) -> Result<Vec<u8>, IoErrno> {
        self.inner.read_all(path)
    }

    fn execute(&mut self, op: IoOp) -> IoDone {
        self.calls += 1;
        assert!(self.calls < LOOPING, "the read waits for ever");
        match op {
            IoOp::ReadAt { .. } => IoDone::Ok(op),
            other => self.inner.execute(other),
        }
    }
}

/// The last chunk of a version whose earlier chunks are in a file the cache lacks: the delivery
/// waits for their block, and so does the count of the derived bytes of the range's documents,
/// until a reading call runs the I/O; then both are whole.
#[test]
fn a_delivery_and_a_count_of_derived_bytes_wait_for_a_block_not_in_memory() {
    let mut r = Replica::unread();
    r.write(b"\x01b", ts(10));
    r.derived(ts(20), &vectors(b"\x01b", ts(10), &[0, 1], false));
    r.flush();
    r.derived(ts(21), &vectors(b"\x01b", ts(10), &[2], true));
    assert_eq!(r.sm.take_derived().unwrap(), vec![], "the earlier passages are not in memory");
    assert_eq!(r.sm.derived_bytes_in(START, END).unwrap(), None);
    let got = r.sm.take_derived_reading(&mut r.disk).unwrap();
    let delivered = Delivered::Passages(vec![passage(0), passage(1), passage(2)]);
    let want = Delivery { index: INDEX, document: b"\x01b".to_vec(), version: ts(10), delivered };
    assert_eq!(got, vec![want]);
    let bytes = passages_size(b"\x01b", ts(10), &[0, 1, 2]);
    assert_eq!(r.sm.derived_bytes_in(START, END).unwrap(), Some(bytes));
}

/// A read of stored derived writes, or of the bytes a new version retires, whose block never
/// comes ends with `DerivedReadError::Unavailable`.
#[test]
fn the_reads_of_stored_derived_writes_whose_block_never_comes_are_unavailable() {
    use crate::sm::DerivedReadError;
    let mut r = Replica::unread();
    r.write(b"\x01b", ts(10));
    r.derived(ts(20), &vectors(b"\x01b", ts(10), &[0], true));
    r.flush();
    r.write(b"\x01b", ts(30));
    let mut disk = Stalled { inner: MemDisk::new(), calls: 0 };
    let stored = r.sm.stored_passages_reading(INDEX, b"\x01b", ts(10), &mut disk);
    assert!(matches!(stored, Err(DerivedReadError::Unavailable)), "{stored:?}");
    let retired = r.sm.derived_bytes_before_reading(INDEX, b"\x01b", ts(30), &mut disk);
    assert!(matches!(retired, Err(DerivedReadError::Unavailable)), "{retired:?}");
}

/// A range opened while the core runs, without waiting for the disk, asks again while a block
/// of its derived state is not in memory, and opens once the LSM's I/O has run.
#[test]
fn a_range_opened_without_the_disk_waits_for_the_blocks_of_its_derived_state() {
    let mut r = Replica::unread();
    r.write(b"\x01b", ts(10));
    r.flush();
    r.write(b"\x01c", ts(11));
    let mark = r.sm.embed_mark(INDEX);
    let open = |r: &Replica| RangeSm::try_open(G, START.to_vec(), END.to_vec(), r.lsm.clone());
    assert!(open(&r).unwrap().is_none(), "a block is not in memory");
    let mut opened = None;
    for _ in 0..MAX_ROUNDS {
        r.lsm.borrow_mut().run_io(&mut r.disk, Nanos::ZERO);
        opened = open(&r).unwrap();
        if opened.is_some() {
            break;
        }
    }
    let mut sm = opened.expect("opened once the blocks came");
    sm.set_embed_catalog(Rc::new(Catalog {
        shape: Some(IndexShape { definition: DEFINITION, dims: DIMS }),
    }));
    assert_eq!(sm.embed_mark(INDEX), mark);
}

/// A local key among the marks that is no mark is passed over when the range opens.
#[test]
fn a_key_among_the_marks_that_is_no_mark_is_passed_over_at_opening() {
    let mut r = Replica::new();
    r.write(b"\x01b", ts(10));
    r.derived(ts(11), &vectors(b"\x01b", ts(10), &[0], true));
    let mark = r.sm.embed_mark(INDEX);
    let (start, _) = crate::local_keys::embed_marks_interval(G);
    let odd = teseladb_lsm::EntryWrite { key: &start, kind: teseladb_lsm::Kind::Put, value: b"x" };
    r.lsm.borrow_mut().write_entry(G, r.index, ts(11), &[odd]).unwrap();
    let r = reopen(r);
    assert_eq!(r.sm.embed_mark(INDEX), mark);
}

/// A range opened over pending versions in a file the cache lacks reads them through the I/O.
#[test]
fn a_range_opens_its_pending_versions_from_a_block_not_in_memory() {
    let mut r = Replica::unread();
    r.write(b"\x01b", ts(10));
    let r = reopen(r);
    assert_eq!(r.sm.embed_mark(INDEX), below(ts(10)), "the version still waits for its order");
}

/// The wait of the reading calls runs the LSM's I/O a bounded number of times and then says to
/// stop, which ends the read with `DerivedReadError::Unavailable`.
#[test]
fn the_reads_of_derived_writes_wait_a_bounded_number_of_io_rounds() {
    let r = Replica::new();
    let mut disk = Stalled { inner: MemDisk::new(), calls: 0 };
    let mut wait = crate::sm::derived_io_wait(&mut disk);
    let rounds = (0..LOOPING).take_while(|_| wait(&r.lsm)).count();
    assert_eq!(rounds, crate::sm::DERIVED_IO_ROUNDS);
}
