//! What the in-memory disk takes for its files. A node of the tests keeps its files in the memory of its cores, and a
//! core stood still for up to a second and a half while the system gave it that memory: a log file of 64 MiB took and
//! zeroed all of them when it was made, before a byte was written, and a file that grew was copied whole each time it
//! outgrew its buffer (perf over a node of the tests, 26-12-2026: 89 % of what its stopped cores ran was this disk).
#![allow(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use teseladb_raftlog::{Disk, FileId, IoDone, IoOp, MemDisk};
use teseladb_types::Bytes;

/// Counts every byte asked for.
struct Asked;

static ASKED: AtomicUsize = AtomicUsize::new(0);

// SAFETY: delegates to `System` without changing anything; it only counts the bytes asked for.
unsafe impl GlobalAlloc for Asked {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ASKED.fetch_add(layout.size(), Ordering::Relaxed);
        // SAFETY: same contract as `GlobalAlloc::alloc`, which the caller upholds.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` was allocated by `System` with this `layout` (every allocation goes through here).
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ASKED.fetch_add(new_size, Ordering::Relaxed);
        // SAFETY: same contract as `GlobalAlloc::realloc`, which the caller upholds.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Asked = Asked;

/// The count is one for the whole process: the tests measure one at a time.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

fn alone() -> MutexGuard<'static, ()> {
    ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner)
}

const MIB: usize = 1 << 20;
const FILE: FileId = FileId(1);

fn done(disk: &mut MemDisk, op: IoOp) {
    let result = disk.execute(op);
    assert!(matches!(result, IoDone::Ok(_)), "{result:?}");
}

/// The bytes at `offset` of the file.
fn read(disk: &mut MemDisk, offset: u64, len: u32) -> Bytes {
    match disk.execute(IoOp::ReadAt { file: FILE, offset, len, token: 0 }) {
        IoDone::Read { data: Ok(data), .. } => data,
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_reserved_file_takes_memory_only_where_it_is_written() {
    let _one = alone();
    let mut disk = MemDisk::new();
    let before = ASKED.load(Ordering::Relaxed);
    done(&mut disk, IoOp::Create { file: FILE, path: "log".into(), prealloc: 64 * MIB as u64 });
    let data = Bytes::from_vec(vec![7; 4096]);
    done(&mut disk, IoOp::WriteAt { file: FILE, offset: 32 * MIB as u64, data, batch: 1 });
    done(&mut disk, IoOp::Sync { file: FILE, batch: 1 });
    let asked = ASKED.load(Ordering::Relaxed) - before;
    assert!(asked < MIB, "{asked} bytes asked for 4096 written in a file of 64 MiB");
    // The reservation is there all the same, and reads as zeros.
    assert_eq!(disk.used(), 64 * MIB as u64);
    assert_eq!(&*read(&mut disk, 0, 16), &[0; 16]);
    assert_eq!(&*read(&mut disk, 32 * MIB as u64 - 2, 4), &[0, 0, 7, 7]);
    assert_eq!(read(&mut disk, 64 * MIB as u64 - 8, 64).len(), 8);
}

/// The log writes zeros over the whole of a file it makes ahead, so that its records find their space written.
#[test]
fn zeros_over_a_reservation_take_no_memory() {
    let _one = alone();
    let mut disk = MemDisk::new();
    done(&mut disk, IoOp::Create { file: FILE, path: "log".into(), prealloc: 64 * MIB as u64 });
    let zeros = Bytes::from_vec(vec![0; MIB]);
    let before = ASKED.load(Ordering::Relaxed);
    for i in 0..64 {
        let data = zeros.clone();
        done(&mut disk, IoOp::WriteAt { file: FILE, offset: i * MIB as u64, data, batch: 1 });
    }
    done(&mut disk, IoOp::Sync { file: FILE, batch: 1 });
    let asked = ASKED.load(Ordering::Relaxed) - before;
    assert!(asked < MIB, "{asked} bytes asked for zeros over zeros");
}

#[test]
fn a_file_that_grows_is_not_copied_again() {
    let _one = alone();
    let mut disk = MemDisk::new();
    done(&mut disk, IoOp::Create { file: FILE, path: "table".into(), prealloc: 0 });
    let (piece, pieces) = (4096_usize, 8192_usize);
    let data = Bytes::from_vec(vec![3; piece]);
    let before = ASKED.load(Ordering::Relaxed);
    for i in 0..pieces {
        let offset = (i * piece) as u64;
        done(&mut disk, IoOp::WriteAt { file: FILE, offset, data: data.clone(), batch: 1 });
        done(&mut disk, IoOp::Sync { file: FILE, batch: 1 });
    }
    let (asked, size) = (ASKED.load(Ordering::Relaxed) - before, piece * pieces);
    assert_eq!(disk.used(), size as u64);
    assert!(asked < size + size / 4, "{asked} bytes asked for a file of {size}");
}
