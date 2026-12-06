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
