//! Blocking access to files that write through, for the device log's writer on a thread of its
//! own (012 FR-041): the files are opened as the engine opens the log's (`O_DSYNC`, and
//! `O_DIRECT` where the file system takes it), so a write ends durable in one system call and
//! goes past the system's cache. A direct file takes whole aligned blocks from aligned memory:
//! every write and read goes through a block-aligned buffer the disk keeps, and one of other
//! bytes than whole blocks reads the blocks around it and writes them back whole.
//!
//! A sync of such a file has nothing to make durable unless the file was made or its size was
//! changed since the last one, and then it is skipped, as the engine skips the sync of a file
//! that writes through: on the measuring disk an `fdatasync` of a file with nothing to write
//! still takes 0.07 ms, a third of the write of a group of the log's records (series s9 of 002).
//!
//! The handles of one disk ([`DurableDisk::another`]) share its table of open files, so a file
//! one of them makes or opens is the others' too: the log's writer writes the records while
//! another thread makes its next file ahead. A handle looks a file up in the shared table once
//! and keeps it, so the writer's path takes no lock (012 FR-008).

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use teseladb_raftlog::{Disk, FileId, IoDone, IoErrno, IoOp};
use teseladb_types::Bytes;

use crate::files::{errno, read_up_to, sync_dir};

/// The block a direct access is aligned to, as an offset, a length and an address.
const BLOCK: usize = 4096;
/// [`BLOCK`] as an offset in a file.
const BLOCK_AT: u64 = 4096;
/// `O_DSYNC`.
const O_DSYNC: i32 = 0o10000;
/// `O_DIRECT` (x86_64 and aarch64 differ).
#[cfg(target_arch = "aarch64")]
const O_DIRECT: i32 = 0o200000;
#[cfg(not(target_arch = "aarch64"))]
const O_DIRECT: i32 = 0o40000;
/// `EINVAL`: what opening with `O_DIRECT` gives on a file system that does not take it.
const EINVAL: i32 = 22;

/// An open file.
#[derive(Debug)]
struct Open {
    file: File,
    /// Whether it is open with `O_DIRECT`.
    direct: bool,
    /// Whether it was made, or its size changed, since its last sync: what a write that ends
    /// durable leaves for a sync to do.
    resized: AtomicBool,
}

/// The open files of a disk, by identifier.
type Table = HashMap<FileId, Arc<Open>>;

/// Memory aligned to a block, grown as the largest access asks.
#[derive(Debug, Default)]
struct Scratch {
    raw: Vec<u8>,
}

impl Scratch {
    /// `len` bytes at an address aligned to a block, with what an earlier access left in them.
    fn take(&mut self, len: usize) -> Result<&mut [u8], IoErrno> {
        if self.raw.len() < len + BLOCK {
            self.raw = vec![0; (len + BLOCK).next_power_of_two()];
        }
        let at = self.raw.as_ptr().align_offset(BLOCK);
        self.raw.get_mut(at..at.saturating_add(len)).ok_or(IoErrno::Io)
    }
}

/// Executes [`IoOp`]s with blocking system calls on files that write through under a directory.
#[derive(Debug)]
pub struct DurableDisk {
    root: Arc<PathBuf>,
    /// The files every handle of the disk opened.
    shared: Arc<Mutex<Table>>,
    /// Those this handle already looked up.
    own: Table,
    scratch: Scratch,
    /// The syncs every handle of the disk asked the system for.
    synced: Arc<AtomicU64>,
}

/// The first and one past the last byte of the whole blocks that hold `len` bytes at `offset`.
fn span(offset: u64, len: usize) -> (u64, u64) {
    (offset / BLOCK_AT * BLOCK_AT, (offset + len as u64).next_multiple_of(BLOCK_AT))
}

/// A count of bytes of a file as one of memory.
fn in_memory(bytes: u64) -> Result<usize, IoErrno> {
    usize::try_from(bytes).map_err(|_| IoErrno::Io)
}

impl DurableDisk {
    /// The disk of the files under `root` (made if it does not exist).
    ///
    /// # Errors
    ///
    /// When the directory cannot be made.
    pub fn open(root: impl Into<PathBuf>) -> io::Result<DurableDisk> {
        let root = root.into();
        fs::create_dir_all(&root)?;
        Ok(DurableDisk {
            root: Arc::new(root),
            shared: Arc::default(),
            own: Table::new(),
            scratch: Scratch::default(),
            synced: Arc::default(),
        })
    }

    /// The syncs of a file the disk asked the system for: those of a file made or resized since
    /// its last one.
    #[must_use]
    pub fn syncs(&self) -> u64 {
        self.synced.load(Ordering::Relaxed)
    }

    /// Another handle of the same disk, for another thread: the files either opens are both's.
    #[must_use]
    pub fn another(&self) -> DurableDisk {
        DurableDisk {
            root: self.root.clone(),
            shared: self.shared.clone(),
            own: Table::new(),
            scratch: Scratch::default(),
            synced: self.synced.clone(),
        }
    }

    fn table(&self) -> std::sync::MutexGuard<'_, Table> {
        // A handle that panicked left the table whole: each change is one insertion or removal.
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn file(&mut self, id: FileId) -> Result<Arc<Open>, IoErrno> {
        if let Some(f) = self.own.get(&id) {
            return Ok(f.clone());
        }
        let found = self.table().get(&id).cloned().ok_or(IoErrno::BadFile)?;
        self.own.insert(id, found.clone());
        Ok(found)
    }

    fn keep(&mut self, id: FileId, open: Open) {
        let open = Arc::new(open);
        self.table().insert(id, open.clone());
        self.own.insert(id, open);
    }

    /// Opens `full` writing through, direct if its file system takes it. A file it makes has
    /// its first sync to do.
    fn open_through(full: &Path, create: bool) -> io::Result<Open> {
        let resized = AtomicBool::new(create);
        let with = |flags: i32| {
            let mut o = OpenOptions::new();
            o.read(true).write(true).create_new(create).custom_flags(flags);
            o.open(full)
        };
        match with(O_DSYNC | O_DIRECT) {
            Ok(file) => Ok(Open { file, direct: true, resized }),
            Err(e) if e.raw_os_error() == Some(EINVAL) => {
                Ok(Open { file: with(O_DSYNC)?, direct: false, resized })
            }
            Err(e) => Err(e),
        }
    }

    /// Reads up to `len` bytes of `f` at `offset`: fewer at the end of the file.
    fn read(&mut self, f: &Open, offset: u64, len: usize) -> Result<Vec<u8>, IoErrno> {
        if !f.direct {
            let mut buf = vec![0u8; len];
            let got = read_up_to(&f.file, &mut buf, offset).map_err(|e| errno(&e))?;
            buf.truncate(got);
            return Ok(buf);
        }
        let (from, to) = span(offset, len);
        let blocks = self.scratch.take(in_memory(to - from)?)?;
        let got = read_up_to(&f.file, blocks, from).map_err(|e| errno(&e))?;
        let skip = in_memory(offset - from)?;
        Ok(blocks[..got].get(skip..).map_or_else(Vec::new, |b| b[..b.len().min(len)].to_vec()))
    }

    /// Writes `data` to `f` at `offset`. A direct file gets whole blocks: those `data` does not
    /// fill keep what the file has in them.
    fn write(&mut self, f: &Open, offset: u64, data: &[u8]) -> Result<(), IoErrno> {
        if !f.direct || data.is_empty() {
            return f.file.write_all_at(data, offset).map_err(|e| errno(&e));
        }
        let (from, to) = span(offset, data.len());
        let whole = from == offset && to == offset + data.len() as u64;
        let blocks = self.scratch.take(in_memory(to - from)?)?;
        if !whole {
            let got = read_up_to(&f.file, blocks, from).map_err(|e| errno(&e))?;
            blocks[got..].fill(0);
        }
        let at = in_memory(offset - from)?;
        blocks[at..at + data.len()].copy_from_slice(data);
        f.file.write_all_at(blocks, from).map_err(|e| errno(&e))
    }

    fn make_parent(&self, full: &Path) -> Result<(), IoErrno> {
        fs::create_dir_all(full.parent().unwrap_or(&self.root)).map_err(|e| errno(&e))
    }

    fn run(&mut self, op: &IoOp) -> Result<Option<Bytes>, IoErrno> {
        let e = |e: io::Error| errno(&e);
        match op {
            IoOp::Create { file, path, prealloc } => {
                let full = self.root.join(path);
                self.make_parent(&full)?;
                let made = DurableDisk::open_through(&full, true).map_err(e)?;
                if let Err(err) = made.file.set_len(*prealloc) {
                    let _ = fs::remove_file(&full);
                    return Err(errno(&err));
                }
                self.keep(*file, made);
            }
            IoOp::Open { file, path } => {
                let opened = DurableDisk::open_through(&self.root.join(path), false).map_err(e)?;
                self.keep(*file, opened);
            }
            IoOp::WriteAt { file, offset, data, .. }
            | IoOp::WriteJoint { file, offset, data, .. } => {
                let f = self.file(*file)?;
                self.write(&f, *offset, data)?;
            }
            IoOp::ReadAt { file, offset, len, .. } => {
                let f = self.file(*file)?;
                return Ok(Some(Bytes::from_vec(self.read(&f, *offset, *len as usize)?)));
            }
            // Each write ended durable: the sync is of what making the file or a change of its
            // size left to do, and of nothing else.
            IoOp::Sync { file, .. } => {
                let f = self.file(*file)?;
                if f.resized.swap(false, Ordering::AcqRel) {
                    self.synced.fetch_add(1, Ordering::Relaxed);
                    if let Err(err) = f.file.sync_data() {
                        f.resized.store(true, Ordering::Release);
                        return Err(errno(&err));
                    }
                }
            }
            IoOp::SyncDir { path } => sync_dir(&self.root.join(path)).map_err(e)?,
            IoOp::Truncate { file, len } => {
                let f = self.file(*file)?;
                f.resized.store(true, Ordering::Release);
                f.file.set_len(*len).map_err(e)?;
            }
            IoOp::Rename { from, to } => {
                fs::rename(self.root.join(from), self.root.join(to)).map_err(e)?;
            }
            IoOp::Link { from, to } => {
                let to = self.root.join(to);
                self.make_parent(&to)?;
                fs::hard_link(self.root.join(from), to).map_err(e)?;
            }
            IoOp::Remove { path } => fs::remove_file(self.root.join(path)).map_err(e)?,
            IoOp::RemoveDir { path } => fs::remove_dir(self.root.join(path)).map_err(e)?,
            IoOp::Close { file } => {
                self.own.remove(file);
                self.table().remove(file).ok_or(IoErrno::BadFile)?;
            }
        }
        Ok(None)
    }
}

impl Disk for DurableDisk {
    fn list(&mut self, dir: &Path) -> Result<Vec<PathBuf>, IoErrno> {
        let mut v = Vec::new();
        for entry in fs::read_dir(self.root.join(dir)).map_err(|e| errno(&e))? {
            v.push(dir.join(entry.map_err(|e| errno(&e))?.file_name()));
        }
        v.sort();
        Ok(v)
    }

    fn read_all(&mut self, path: &Path) -> Result<Vec<u8>, IoErrno> {
        fs::read(self.root.join(path)).map_err(|e| errno(&e))
    }

    fn execute(&mut self, op: IoOp) -> IoDone {
        let result = self.run(&op);
        match (op, result) {
            (IoOp::ReadAt { token, .. }, r) => {
                IoDone::Read { token, data: r.map(Option::unwrap_or_default) }
            }
            (op, Ok(_)) => IoDone::Ok(op.without_data()),
            (op, Err(errno)) => IoDone::Err { op: op.without_data(), errno },
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    /// A directory of its own for a test. Its file system takes `O_DIRECT` or not: the disk
    /// reads and writes the same bytes either way.
    fn dir(name: &str) -> PathBuf {
        let name = format!("teseladb-durable-{name}-{}", std::process::id());
        let root = std::env::temp_dir().join(name);
        let _ = fs::remove_dir_all(&root);
        root
    }

    fn ok(d: &mut DurableDisk, op: IoOp) {
        let r = d.execute(op.clone());
        assert_eq!(r, IoDone::Ok(op.without_data()), "{op:?}");
    }

    fn read(d: &mut DurableDisk, file: FileId, offset: u64, len: u32) -> Vec<u8> {
        match d.execute(IoOp::ReadAt { file, offset, len, token: 1 }) {
            IoDone::Read { token: 1, data: Ok(b) } => b.to_vec(),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_blocks_that_hold_some_bytes_are_whole() {
        assert_eq!(span(0, 4096), (0, 4096));
        assert_eq!(span(4096, 8192), (4096, 12288));
        assert_eq!(span(1, 1), (0, 4096));
        assert_eq!(span(4095, 2), (0, 8192));
        assert_eq!(span(8192, 0), (8192, 8192));
    }

    #[test]
    fn aligned_memory_starts_at_a_block_and_keeps_its_bytes() {
        let mut s = Scratch::default();
        for len in [4096usize, 1, 3 * 4096, 4096] {
            let b = s.take(len).unwrap();
            assert_eq!((b.as_ptr().align_offset(BLOCK), b.len()), (0, len));
            b.fill(9);
        }
        assert_eq!(s.take(8).unwrap()[..8], [9; 8]);
    }

    #[test]
    fn a_durable_disk_writes_whole_blocks_and_other_bytes_and_reads_them_back() {
        let root = dir("rw");
        let mut d = DurableDisk::open(&root).unwrap();
        let a = FileId(1);
        ok(&mut d, IoOp::Create { file: a, path: "log/1".into(), prealloc: 3 * 4096 });
        let block: Vec<u8> = (0..8192u32).map(|i| (i % 251) as u8).collect();
        let whole = Bytes::from_vec(block.clone());
        ok(&mut d, IoOp::WriteAt { file: a, offset: 4096, data: whole, batch: 0 });
        ok(&mut d, IoOp::Sync { file: a, batch: 0 });
        assert_eq!(read(&mut d, a, 4096, 8192), block);
        assert_eq!(read(&mut d, a, 4100, 10), block[4..14]);
        assert_eq!(read(&mut d, a, 0, 4096), vec![0; 4096], "the space reserved reads as zeros");
        assert_eq!(read(&mut d, a, 3 * 4096 - 2, 100), block[8190..], "the end of the file");
        assert_eq!(read(&mut d, a, 3 * 4096, 100), Vec::<u8>::new());
        // Other bytes than whole blocks keep what is around them.
        ok(&mut d, IoOp::WriteAt { file: a, offset: 4094, data: Bytes::from("abcd"), batch: 0 });
        assert_eq!(read(&mut d, a, 4092, 8), [0, 0, b'a', b'b', b'c', b'd', block[2], block[3]]);
        ok(&mut d, IoOp::WriteAt { file: a, offset: 0, data: Bytes::new(), batch: 0 });
        ok(&mut d, IoOp::Truncate { file: a, len: 4096 });
        assert_eq!(read(&mut d, a, 4090, 100), [0, 0, 0, 0, b'a', b'b']);
        ok(&mut d, IoOp::Close { file: a });
        assert_eq!(d.read_all(Path::new("log/1")).unwrap().len(), 4096);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_sync_reaches_the_system_only_for_a_file_made_or_resized_since_its_last_one() {
        let root = dir("syncs");
        let mut d = DurableDisk::open(&root).unwrap();
        let a = FileId(1);
        let block = || Bytes::from_vec(vec![3; 4096]);
        let sync = IoOp::Sync { file: a, batch: 0 };
        ok(&mut d, IoOp::Create { file: a, path: "log/1".into(), prealloc: 2 * 4096 });
        ok(&mut d, IoOp::WriteAt { file: a, offset: 0, data: block(), batch: 0 });
        ok(&mut d, sync.clone());
        assert_eq!(d.syncs(), 1, "the file was made");
        // The writes of a group of records end durable: their syncs have nothing to do.
        for at in [0, 4096, 0] {
            ok(&mut d, IoOp::WriteAt { file: a, offset: at, data: block(), batch: 0 });
            ok(&mut d, sync.clone());
        }
        assert_eq!(d.syncs(), 1);
        ok(&mut d, IoOp::Truncate { file: a, len: 4096 });
        let mut other = d.another();
        ok(&mut other, sync.clone());
        ok(&mut d, sync.clone());
        assert_eq!((d.syncs(), other.syncs()), (2, 2), "one sync after the change of size");
        // A file opened as it was has nothing to sync either.
        ok(&mut d, IoOp::Close { file: a });
        ok(&mut d, IoOp::Open { file: a, path: "log/1".into() });
        ok(&mut d, IoOp::WriteAt { file: a, offset: 0, data: block(), batch: 0 });
        ok(&mut d, sync);
        assert_eq!(d.syncs(), 2);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_handles_of_a_durable_disk_share_their_files() {
        let root = dir("shared");
        let mut d = DurableDisk::open(&root).unwrap();
        let mut other = d.another();
        let (a, b) = (FileId(1), FileId(2));
        // A file another thread makes is the first handle's too, and the other way round.
        let made = std::thread::spawn(move || {
            ok(&mut other, IoOp::Create { file: a, path: "log/1".into(), prealloc: 4096 });
            let data = Bytes::from_vec(vec![7; 4096]);
            ok(&mut other, IoOp::WriteAt { file: a, offset: 0, data, batch: 0 });
            ok(&mut other, IoOp::Rename { from: "log/1".into(), to: "log/2".into() });
            ok(&mut other, IoOp::SyncDir { path: "log".into() });
            other
        });
        let mut other = made.join().unwrap();
        assert_eq!(read(&mut d, a, 0, 4096), vec![7; 4096]);
        ok(&mut d, IoOp::Open { file: b, path: "log/2".into() });
        assert_eq!(read(&mut other, b, 4094, 2), [7, 7]);
        assert_eq!(d.list(Path::new("log")).unwrap(), [PathBuf::from("log/2")]);
        // Closed by one, it is gone for a handle that had not used it.
        ok(&mut d, IoOp::Close { file: b });
        let mut third = d.another();
        let gone = third.execute(IoOp::Sync { file: b, batch: 0 });
        assert!(matches!(gone, IoDone::Err { errno: IoErrno::BadFile, .. }), "{gone:?}");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_durable_disk_names_its_errors() {
        let root = dir("errors");
        let mut d = DurableDisk::open(&root).unwrap();
        let err = |d: &mut DurableDisk, op: IoOp| match d.execute(op) {
            IoDone::Err { errno, .. } => errno,
            other => panic!("{other:?}"),
        };
        let a = FileId(1);
        ok(&mut d, IoOp::Create { file: a, path: "m/x".into(), prealloc: 0 });
        ok(&mut d, IoOp::Link { from: "m/x".into(), to: "n/y".into() });
        let again = IoOp::Create { file: FileId(2), path: "m/x".into(), prealloc: 0 };
        assert_eq!(err(&mut d, again), IoErrno::AlreadyExists);
        let none = IoOp::Open { file: FileId(2), path: "none".into() };
        assert_eq!(err(&mut d, none), IoErrno::NotFound);
        assert_eq!(err(&mut d, IoOp::Close { file: FileId(9) }), IoErrno::BadFile);
        assert_eq!(err(&mut d, IoOp::RemoveDir { path: "m".into() }), IoErrno::NotEmpty);
        let unread = d.execute(IoOp::ReadAt { file: FileId(9), offset: 0, len: 1, token: 5 });
        assert_eq!(unread, IoDone::Read { token: 5, data: Err(IoErrno::BadFile) });
        ok(&mut d, IoOp::Remove { path: "n/y".into() });
        ok(&mut d, IoOp::RemoveDir { path: "n".into() });
        ok(&mut d, IoOp::Close { file: a });
        assert_eq!(d.list(Path::new("none")), Err(IoErrno::NotFound));
        fs::remove_dir_all(&root).unwrap();
    }
}
