//! The node's temporary store for aggregation stages that pass their memory (010 FR-010, T024):
//! each run is a file `spill-<n>.bson` under `<data>/tmp`, written, read and removed through the
//! engine's disk executor of the shard whose command asks (023 FR-010), so a spill never blocks
//! the shard; what a previous process left there goes at startup.
//!
//! Each operation opens the run's file, works on it and closes it: a cursor's runs may be read on
//! another shard than the one that wrote them (its `getMore` on another connection), and no shard
//! keeps a file of a run another shard removes.
//!
//! The same directory holds the files the SQL's operators spill (025 FR-035, `crate::sql::spill`).
//! [`TempStore`] is what both share: the directory, the node's ring when it encrypts at rest, and the
//! bytes their files hold. With a ring every file is sealed with a data key of its own, wrapped by the
//! node's master key and written at its head ([`WRAPPED_KEY_LEN`] bytes), so a file read on another
//! shard, or left on disk by a process that died, opens only with the node's keys. The SQL's spill
//! stops with `OutOfDiskSpace` (14031) when the volume's free space would drop under
//! [`FREE_FLOOR_PERCENT`] or the temporary files would pass a [`TEMP_SHARE_DIVISOR`]th of the volume
//! ([`room`]), so that the log and the LSM always have room.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use teseladb::engine::core::reactor::internal::at_destroy;
use teseladb_crypto::at_rest::{CipherMode, Encryption, FileKey, TRAILER_LEN, WRAPPED_KEY_LEN};
use teseladb_exec::pipeline::spill::SpillStore;
use teseladb_io::engine::disk::{DiskPlace, ShardDisk};
use teseladb_mql::{MqlError, codes};
use teseladb_raftlog::{Disk, FileId, IoDone, IoErrno, IoOp};

/// The least free space, in percent of the data volume, a spill of the SQL leaves (FR-035).
pub const FREE_FLOOR_PERCENT: u64 = 15;
/// The temporary files hold at most this fraction of the data volume: a quarter (FR-035).
pub const TEMP_SHARE_DIVISOR: u64 = 4;
/// The bytes the temporary files may grow by before the volume's space is measured again: between
/// two measures the store takes what it wrote itself off the last one.
pub const SPACE_EVERY_BYTES: u64 = 64 << 20;
/// The plain bytes of each sealed block of an aggregation's run: a read of a range opens only the
/// blocks it covers.
pub const SEAL_BLOCK: usize = 64 << 10;
/// The first number of the files of the SQL: those of the aggregations' runs count from 0, so the
/// numbers of the two never meet on a shard's executor.
const SQL_FILES_FROM: u32 = 1 << 31;
/// The code of `OutOfDiskSpace`.
pub const OUT_OF_DISK_SPACE: i32 = 14031;

/// The space of the data volume.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Space {
    /// Bytes free.
    pub free: u64,
    /// Bytes of the volume.
    pub total: u64,
}

impl Space {
    /// The space `teseladb_sys::host::fs_usage` gives as `(used, total)`.
    #[must_use]
    pub fn of_usage((used, total): (u64, u64)) -> Space {
        Space { free: total.saturating_sub(used), total }
    }
}

/// Whether `adding` more bytes of temporary files fit, with the volume at `space` and the temporary
/// files holding `held` (FR-035): the free space stays at [`FREE_FLOOR_PERCENT`] or more, and the
/// temporary files at a [`TEMP_SHARE_DIVISOR`]th of the volume or less.
///
/// # Errors
///
/// What stops the spill, as the message of `OutOfDiskSpace`.
pub fn room(space: Space, held: u64, adding: u64) -> Result<(), String> {
    let free_after = space.free.saturating_sub(adding);
    if u128::from(free_after) * 100 < u128::from(space.total) * u128::from(FREE_FLOOR_PERCENT) {
        return Err(format!(
            "spilling {adding} bytes would leave {free_after} of the {} bytes of the data volume \
             free, under {FREE_FLOOR_PERCENT}%",
            space.total
        ));
    }
    let ceiling = space.total / TEMP_SHARE_DIVISOR;
    if held.saturating_add(adding) > ceiling {
        return Err(format!(
            "the temporary files would hold {} bytes, over a quarter of the data volume ({ceiling})",
            held.saturating_add(adding)
        ));
    }
    Ok(())
}

/// The node's temporary store: its directory, the node's ring, and the bytes its files hold.
#[derive(Debug)]
pub struct TempStore {
    root: PathBuf,
    volume: PathBuf,
    ring: Option<Encryption>,
    held: AtomicU64,
    next_file: AtomicU32,
    /// The volume's space at the last measure and the bytes held then.
    measured: Mutex<Option<(Space, u64)>>,
}

impl TempStore {
    /// The store of the directory `root` on the data volume of `volume`, sealed with `ring` when
    /// the node encrypts at rest.
    #[must_use]
    pub fn new(root: PathBuf, volume: PathBuf, ring: Option<Encryption>) -> TempStore {
        TempStore {
            root,
            volume,
            ring,
            held: AtomicU64::new(0),
            next_file: AtomicU32::new(SQL_FILES_FROM),
            measured: Mutex::new(None),
        }
    }

    /// The directory of the files.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The directory whose volume the files take space from.
    #[must_use]
    pub fn volume(&self) -> &Path {
        &self.volume
    }

    /// The node's ring, when it encrypts at rest.
    #[must_use]
    pub fn ring(&self) -> Option<&Encryption> {
        self.ring.as_ref()
    }

    /// The bytes the files hold now.
    #[must_use]
    pub fn held(&self) -> u64 {
        self.held.load(Ordering::Relaxed)
    }

    /// Counts `bytes` more in the files.
    pub fn add_held(&self, bytes: u64) {
        self.held.fetch_add(bytes, Ordering::Relaxed);
    }

    /// Counts `bytes` fewer in the files.
    pub fn sub_held(&self, bytes: u64) {
        let _ = self
            .held
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |h| Some(h.saturating_sub(bytes)));
    }

    /// A number for a new file of the SQL, unique in the node's process.
    #[must_use]
    pub fn next_file(&self) -> u32 {
        self.next_file.fetch_add(1, Ordering::Relaxed).max(SQL_FILES_FROM)
    }

    /// Whether the volume's space must be measured before the next write: never measured, or the
    /// files grew by [`SPACE_EVERY_BYTES`] since.
    #[must_use]
    pub fn needs_space(&self) -> bool {
        let measured = *self.measured.lock().unwrap_or_else(PoisonError::into_inner);
        measured.is_none_or(|(_, then)| self.held().saturating_sub(then) >= SPACE_EVERY_BYTES)
    }

    /// Keeps `space` as the volume's space now.
    pub fn measured(&self, space: Space) {
        *self.measured.lock().unwrap_or_else(PoisonError::into_inner) = Some((space, self.held()));
    }

    /// Measures the volume's space now: a `statvfs`, which blocks, so off a shard (`blocking::
    /// offload`) or where blocking is allowed.
    #[must_use]
    pub fn measure(volume: &Path) -> Option<Space> {
        teseladb_sys::host::fs_usage(volume).ok().map(Space::of_usage)
    }

    /// Whether `adding` more bytes fit ([`room`]), with the last measure less what the files grew
    /// by since; with no measure yet, they fit.
    ///
    /// # Errors
    ///
    /// What stops the spill.
    pub fn check(&self, adding: u64) -> Result<(), String> {
        let measured = *self.measured.lock().unwrap_or_else(PoisonError::into_inner);
        let Some((space, then)) = measured else {
            return Ok(());
        };
        let grown = self.held().saturating_sub(then);
        let now = Space { free: space.free.saturating_sub(grown), total: space.total };
        room(now, self.held(), adding)
    }
}

/// The bytes `plain` bytes take once sealed in `mode`, with their trailer.
#[must_use]
pub fn sealed_len(mode: CipherMode, plain: usize) -> usize {
    let body = match mode {
        // PKCS#7: always one more block, whole.
        CipherMode::Cbc => plain - plain % 16 + 16,
        CipherMode::Gcm => plain,
    };
    body + TRAILER_LEN
}

/// What block `index` of the file named `name` is bound to: a block moved to another place or
/// another file does not open.
#[must_use]
pub fn block_aad(name: &str, index: u64) -> Vec<u8> {
    let mut aad = Vec::with_capacity(name.len() + 8);
    aad.extend_from_slice(name.as_bytes());
    aad.extend_from_slice(&index.to_le_bytes());
    aad
}

/// `plain` sealed with `key` and bound to `aad`: the ciphertext, then its trailer.
///
/// # Errors
///
/// The key sealed its last block, or the random generator needs a new seed.
pub fn seal(key: &FileKey, aad: &[u8], plain: &[u8]) -> Result<Vec<u8>, String> {
    let (mut sealed, trailer) = key.seal(aad, plain).map_err(|e| e.to_string())?;
    sealed.extend_from_slice(&trailer);
    Ok(sealed)
}

/// The plain bytes of `sealed`, made by [`seal`] with `key` and `aad`.
///
/// # Errors
///
/// It is shorter than its trailer, or not what was sealed there.
pub fn open(key: &FileKey, aad: &[u8], sealed: &[u8]) -> Result<Vec<u8>, String> {
    let Some(at) = sealed.len().checked_sub(TRAILER_LEN) else {
        return Err("a sealed block shorter than its trailer".to_owned());
    };
    let (body, trailer) = sealed.split_at(at);
    let trailer: &[u8; TRAILER_LEN] =
        trailer.try_into().map_err(|_| "a sealed block without its trailer".to_owned())?;
    key.open(aad, body, trailer).map_err(|e| e.to_string())
}

/// A new data key of `ring` and its wrapped form, the head of a new sealed file.
///
/// # Errors
///
/// The ring cannot make a key.
pub fn new_key(ring: &Encryption) -> Result<(FileKey, [u8; WRAPPED_KEY_LEN]), String> {
    ring.0.new_file_key().map_err(|e| e.to_string())
}

/// The data key of a sealed file whose head is `head`.
///
/// # Errors
///
/// The head was not wrapped by this node's master key.
pub fn key_of(ring: &Encryption, head: &[u8]) -> Result<FileKey, String> {
    ring.0.open_file_key(head).map_err(|e| e.to_string())
}

/// The directory of the runs, inside the data directory.
pub const SPILL_DIR: &str = "tmp";

/// Gives the disk the store works on where it is called.
pub trait SpillDisk: std::fmt::Debug + Send + Sync {
    /// The disk of the caller, a handle that waits only for this operation.
    ///
    /// # Errors
    ///
    /// When there is no disk where it is called.
    fn disk(&self) -> Result<Box<dyn Disk>, MqlError>;
}

/// The disk executor of the calling shard, rooted at the directory of the runs; made on the
/// shard's first spill.
#[derive(Debug)]
pub struct ShardSpillDisk {
    root: PathBuf,
}

impl ShardSpillDisk {
    /// The executors rooted at `root`.
    #[must_use]
    pub fn new(root: PathBuf) -> ShardSpillDisk {
        ShardSpillDisk { root }
    }
}

thread_local! {
    /// The executors of this shard, by root.
    static SHARD_DISKS: RefCell<HashMap<PathBuf, ShardDisk>> = RefCell::new(HashMap::new());
}

impl SpillDisk for ShardSpillDisk {
    fn disk(&self) -> Result<Box<dyn Disk>, MqlError> {
        Ok(Box::new(self.shard_disk()?))
    }
}

impl ShardSpillDisk {
    /// The executor of the calling shard, opened on its first use; the SQL's coroutine calls it
    /// without waiting ([`ShardDisk::call`]).
    ///
    /// # Errors
    ///
    /// Outside an engine thread, or when the directory cannot be opened.
    pub fn shard_disk(&self) -> Result<ShardDisk, MqlError> {
        if !teseladb_io::engine::wait::in_engine_thread() {
            return Err(failed("reach", IoErrno::Io));
        }
        let kept = SHARD_DISKS.with(|d| d.borrow().get(&self.root).cloned());
        let disk = match kept {
            Some(d) => d,
            None => {
                // Opened without holding the map: the open waits for the engine.
                let d = DiskPlace::Files(self.root.clone())
                    .on_shard()
                    .map_err(|_| failed("open the directory of", IoErrno::Io))?;
                SHARD_DISKS.with(|m| {
                    let mut m = m.borrow_mut();
                    if m.is_empty() {
                        // The executors go while the reactor still runs, not with the thread's
                        // locals once it is gone.
                        at_destroy(|| {
                            drop(SHARD_DISKS.with(|m| std::mem::take(&mut *m.borrow_mut())))
                        });
                    }
                    m.insert(self.root.clone(), d.clone());
                });
                d
            }
        };
        Ok(disk)
    }
}

/// A store over the disks `S` gives.
#[derive(Debug)]
pub struct DiskSpill<S: SpillDisk> {
    disks: S,
    next: AtomicU64,
    /// The node's temporary store: its ring seals the runs, and their bytes count in it.
    temp: Option<Arc<TempStore>>,
    /// The bytes of each run on disk, given back to `temp` when it goes.
    sizes: Mutex<HashMap<u64, u64>>,
}

fn failed(what: &str, errno: IoErrno) -> MqlError {
    MqlError::new(codes::INTERNAL_ERROR, format!("{what} a spilled run: {errno:?}"))
}

fn path(run: u64) -> PathBuf {
    PathBuf::from(format!("spill-{run}.bson"))
}

fn file(run: u64) -> FileId {
    FileId(u32::try_from(run % u64::from(u32::MAX)).unwrap_or(0))
}

fn done(d: IoDone, what: &str) -> Result<(), MqlError> {
    match d {
        IoDone::Err { errno, .. } => Err(failed(what, errno)),
        IoDone::Ok(_) | IoDone::Read { .. } => Ok(()),
    }
}

/// Removes the runs a previous process left on `disk` (the directory of the runs, read before
/// the engine runs).
///
/// # Errors
///
/// When the directory cannot be read or a run removed.
pub fn clear(disk: &mut dyn Disk) -> Result<(), MqlError> {
    // A directory not made yet holds no runs; the first one makes it.
    let left = match disk.list(&PathBuf::new()) {
        Ok(left) => left,
        Err(IoErrno::NotFound) => Vec::new(),
        Err(e) => return Err(failed("list", e)),
    };
    for p in left {
        done(disk.execute(IoOp::Remove { path: p }), "remove")?;
    }
    Ok(())
}

impl<S: SpillDisk> DiskSpill<S> {
    /// The store over the disks of `disks`, in clear and counted nowhere.
    pub fn new(disks: S) -> DiskSpill<S> {
        DiskSpill { disks, next: AtomicU64::new(0), temp: None, sizes: Mutex::default() }
    }

    /// The store over the disks of `disks` in the node's temporary store `temp`: sealed with its
    /// ring when the node encrypts at rest (025 FR-035), and counted in its bytes.
    pub fn in_temp(disks: S, temp: Arc<TempStore>) -> DiskSpill<S> {
        DiskSpill { temp: Some(temp), ..DiskSpill::new(disks) }
    }

    fn ring(&self) -> Option<&Encryption> {
        self.temp.as_deref().and_then(TempStore::ring)
    }

    /// What a run of `bytes` is on disk: `bytes`, or with a ring the wrapped key of the run and
    /// its blocks of [`SEAL_BLOCK`] bytes sealed one by one.
    fn on_disk(&self, run: u64, bytes: &[u8]) -> Result<Vec<u8>, MqlError> {
        let Some(ring) = self.ring() else {
            return Ok(bytes.to_vec());
        };
        let sealing = |e: String| MqlError::new(codes::INTERNAL_ERROR, format!("seal a run: {e}"));
        let (key, head) = new_key(ring).map_err(sealing)?;
        let name = run_name(run);
        let blocks = bytes.len().div_ceil(SEAL_BLOCK);
        let mut out =
            Vec::with_capacity(WRAPPED_KEY_LEN + blocks * sealed_len(key.mode(), SEAL_BLOCK));
        out.extend_from_slice(&head);
        for (i, block) in bytes.chunks(SEAL_BLOCK).enumerate() {
            out.extend(seal(&key, &block_aad(&name, i as u64), block).map_err(sealing)?);
        }
        Ok(out)
    }

    /// `len` plain bytes from `offset` of the sealed run `run`, open as `f` on `d`.
    fn read_sealed(
        ring: &Encryption,
        d: &mut dyn Disk,
        (run, f): (u64, FileId),
        offset: u64,
        len: usize,
    ) -> Result<Vec<u8>, MqlError> {
        let opening = |e: String| MqlError::new(codes::INTERNAL_ERROR, format!("open a run: {e}"));
        let head = read_at(d, f, 0, WRAPPED_KEY_LEN, run)?;
        let key = key_of(ring, &head).map_err(opening)?;
        if len == 0 {
            return Ok(Vec::new());
        }
        let block = SEAL_BLOCK as u64;
        let stride = sealed_len(key.mode(), SEAL_BLOCK);
        let first = offset / block;
        let last = (offset + len as u64 - 1) / block;
        let at = WRAPPED_KEY_LEN as u64 + first * stride as u64;
        let span = usize::try_from(last - first + 1).unwrap_or(usize::MAX).saturating_mul(stride);
        let sealed = read_at(d, f, at, span, run)?;
        let name = run_name(run);
        let mut plain = Vec::with_capacity(span);
        for (i, piece) in sealed.chunks(stride).enumerate() {
            let aad = block_aad(&name, first + i as u64);
            plain.extend(open(&key, &aad, piece).map_err(opening)?);
        }
        let from = usize::try_from(offset - first * block).unwrap_or(usize::MAX).min(plain.len());
        let to = from.saturating_add(len).min(plain.len());
        plain.truncate(to);
        plain.drain(..from);
        Ok(plain)
    }
}

/// The name of run `run`, which its sealed blocks are bound to.
fn run_name(run: u64) -> String {
    format!("spill-{run}.bson")
}

/// `len` bytes at `offset` of the open file `f` (fewer at its end).
fn read_at(
    d: &mut dyn Disk,
    f: FileId,
    offset: u64,
    len: usize,
    token: u64,
) -> Result<Vec<u8>, MqlError> {
    let len = u32::try_from(len).unwrap_or(u32::MAX);
    match d.execute(IoOp::ReadAt { file: f, offset, len, token }) {
        IoDone::Read { data: Ok(b), .. } => Ok(b.to_vec()),
        IoDone::Read { data: Err(e), .. } | IoDone::Err { errno: e, .. } => Err(failed("read", e)),
        IoDone::Ok(_) => Ok(Vec::new()),
    }
}

impl<S: SpillDisk> SpillStore for DiskSpill<S> {
    fn write(&self, bytes: &[u8]) -> Result<u64, MqlError> {
        let mut d = self.disks.disk()?;
        let run = self.next.fetch_add(1, Ordering::Relaxed);
        let f = file(run);
        let data = self.on_disk(run, bytes)?;
        let size = data.len() as u64;
        done(d.execute(IoOp::Create { file: f, path: path(run), prealloc: 0 }), "create")?;
        let data = teseladb_types::Bytes::from(data);
        let op = IoOp::WriteAt { file: f, offset: 0, data, batch: 0 };
        let written = done(d.execute(op), "write");
        let _closed = d.execute(IoOp::Close { file: f });
        if let Err(e) = written {
            // Nobody learns the number of a run whose write failed, so nobody would remove it: it goes now, and its
            // bytes are never counted in the temporary store (a full disk would otherwise keep them there for good).
            let _removed = d.execute(IoOp::Remove { path: path(run) });
            return Err(e);
        }
        if let Some(temp) = &self.temp {
            temp.add_held(size);
            self.sizes.lock().unwrap_or_else(PoisonError::into_inner).insert(run, size);
        }
        Ok(run)
    }

    fn read(&self, run: u64, offset: u64, len: usize) -> Result<Vec<u8>, MqlError> {
        let mut d = self.disks.disk()?;
        let f = file(run);
        done(d.execute(IoOp::Open { file: f, path: path(run) }), "open")?;
        let read = match self.ring() {
            Some(ring) => Self::read_sealed(ring, d.as_mut(), (run, f), offset, len),
            None => read_at(d.as_mut(), f, offset, len, run),
        };
        let _closed = d.execute(IoOp::Close { file: f });
        read
    }

    fn remove(&self, run: u64) {
        if let Some(temp) = &self.temp {
            let size = self.sizes.lock().unwrap_or_else(PoisonError::into_inner).remove(&run);
            temp.sub_held(size.unwrap_or(0));
        }
        // A run that cannot go stays until the next start removes it.
        if let Ok(mut d) = self.disks.disk() {
            let _removed = d.execute(IoOp::Remove { path: path(run) });
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use std::path::Path;
    use std::sync::{Arc, Mutex, PoisonError};

    use super::*;
    use teseladb_raftlog::MemDisk;

    /// One disk in memory behind every handle, for the tests (no engine runs here).
    #[derive(Debug, Clone)]
    struct Shared(Arc<Mutex<MemDisk>>);

    impl Default for Shared {
        fn default() -> Shared {
            Shared(Arc::new(Mutex::new(MemDisk::new())))
        }
    }

    impl Disk for Shared {
        fn list(&mut self, dir: &Path) -> Result<Vec<PathBuf>, IoErrno> {
            self.0.lock().unwrap_or_else(PoisonError::into_inner).list(dir)
        }

        fn read_all(&mut self, path: &Path) -> Result<Vec<u8>, IoErrno> {
            self.0.lock().unwrap_or_else(PoisonError::into_inner).read_all(path)
        }

        fn execute(&mut self, op: IoOp) -> IoDone {
            self.0.lock().unwrap_or_else(PoisonError::into_inner).execute(op)
        }
    }

    impl SpillDisk for Shared {
        fn disk(&self) -> Result<Box<dyn Disk>, MqlError> {
            Ok(Box::new(self.clone()))
        }
    }

    /// The names of the runs on the store's disk.
    fn names(d: &Shared) -> Vec<PathBuf> {
        d.clone().list(&PathBuf::new()).unwrap_or_default()
    }

    /// A disk in memory with a run a previous process left.
    fn left_behind() -> Shared {
        let mut d = Shared::default();
        let left = PathBuf::from("spill-9.bson");
        let ops = [
            IoOp::Create { file: FileId(1), path: left.clone(), prealloc: 0 },
            IoOp::WriteAt { file: FileId(1), offset: 0, data: b"left".as_slice().into(), batch: 0 },
            IoOp::Close { file: FileId(1) },
        ];
        for op in ops {
            assert!(matches!(d.execute(op), IoDone::Ok(_)));
        }
        d
    }

    #[test]
    fn runs_are_files_read_in_pieces_and_removed() {
        let d = left_behind();
        clear(&mut d.clone()).unwrap();
        assert!(names(&d).is_empty(), "what a previous process left goes");
        let s = DiskSpill::new(d.clone());
        let a = s.write(b"hello world").unwrap();
        let b = s.write(b"xyz").unwrap();
        assert_eq!(s.read(a, 6, 100).unwrap(), b"world");
        assert_eq!(s.read(b, 0, 2).unwrap(), b"xy");
        s.remove(a);
        assert_eq!(names(&d), [PathBuf::from("spill-1.bson")]);
        assert!(s.read(a, 0, 1).is_err());
    }

    #[test]
    fn a_sort_past_its_limit_goes_through_the_files() {
        use teseladb_bson::{Document, RawDoc};
        let d = Shared::default();
        let s = DiskSpill::new(d.clone());
        let spec = Document::new().with("s", Document::new().with("k", -1));
        let bytes = spec.to_bytes().unwrap();
        let raw = RawDoc::from_bytes(&bytes).unwrap();
        let spec = teseladb_exec::pipeline::sort::SortSpec::parse(raw.get("s").unwrap()).unwrap();
        let docs: Vec<Document> =
            (0..3_000).map(|i: i32| Document::new().with("k", (i * 31) % 1000)).collect();
        let expected = spec.sort(docs.clone(), None).unwrap();
        let out = teseladb_exec::pipeline::spill::sort_runs(&spec, docs, None, 4_096, &s).unwrap();
        assert_eq!(out, expected);
        assert!(names(&d).is_empty(), "every run is removed");
    }

    /// A disk whose writes fail as those of a full volume do.
    #[derive(Debug, Clone, Default)]
    struct Full(Shared);

    impl Disk for Full {
        fn list(&mut self, dir: &Path) -> Result<Vec<PathBuf>, IoErrno> {
            self.0.list(dir)
        }

        fn read_all(&mut self, path: &Path) -> Result<Vec<u8>, IoErrno> {
            self.0.read_all(path)
        }

        fn execute(&mut self, op: IoOp) -> IoDone {
            match op {
                IoOp::WriteAt { .. } => {
                    IoDone::Err { op: op.without_data(), errno: IoErrno::NoSpace }
                }
                other => self.0.execute(other),
            }
        }
    }

    impl SpillDisk for Full {
        fn disk(&self) -> Result<Box<dyn Disk>, MqlError> {
            Ok(Box::new(self.clone()))
        }
    }

    #[test]
    fn a_run_whose_write_fails_is_removed_at_once_and_counts_nothing_in_the_store() {
        let d = Full::default();
        let temp = Arc::new(TempStore::new(PathBuf::from("tmp"), PathBuf::from("."), None));
        let s = DiskSpill::in_temp(d.clone(), Arc::clone(&temp));
        assert!(s.write(b"rows of an aggregation").is_err());
        assert_eq!(temp.held(), 0, "nobody could remove it, so it never counts");
        assert!(names(&d.0).is_empty(), "the file goes with the failed write");
    }

    #[test]
    fn outside_an_engine_thread_the_shards_disk_is_not_there() {
        let s = DiskSpill::new(ShardSpillDisk::new(PathBuf::from("/nonexistent")));
        assert!(s.write(b"x").is_err());
        assert!(s.read(0, 0, 1).is_err());
        s.remove(0);
    }

    /// A temporary store of a node that encrypts at rest with mode `mode`.
    fn sealed_temp(mode: CipherMode) -> Arc<TempStore> {
        let ring = crate::at_rest::ring(&[7; crate::at_rest::KEY_LEN], mode);
        Arc::new(TempStore::new(PathBuf::from("tmp"), PathBuf::from("."), Some(ring)))
    }

    #[test]
    fn the_runs_of_a_node_that_encrypts_are_sealed_and_read_back_in_any_range() {
        for mode in [CipherMode::Cbc, CipherMode::Gcm] {
            let d = Shared::default();
            let temp = sealed_temp(mode);
            let s = DiskSpill::in_temp(d.clone(), Arc::clone(&temp));
            let plain: Vec<u8> = (0..(3 * SEAL_BLOCK + 123)).map(|i| (i % 251) as u8).collect();
            let run = s.write(&plain).unwrap();
            let on_disk = d.clone().read_all(&path(run)).unwrap();
            assert!(on_disk.len() > plain.len(), "the wrapped key and the trailers");
            assert!(
                !on_disk.windows(64).any(|w| w == &plain[1_000..1_064]),
                "no plain byte of the run on disk"
            );
            assert_eq!(temp.held(), on_disk.len() as u64, "the run counts in the store");
            for (offset, len) in [(0, 10), (SEAL_BLOCK - 5, 10), (2 * SEAL_BLOCK + 7, 5_000)] {
                let got = s.read(run, offset as u64, len).unwrap();
                assert_eq!(got, &plain[offset..offset + len], "{mode:?} {offset} {len}");
            }
            let tail = s.read(run, (plain.len() - 3) as u64, 100).unwrap();
            assert_eq!(tail, &plain[plain.len() - 3..], "a range past the end stops at it");
            s.remove(run);
            assert_eq!(temp.held(), 0, "a removed run gives its bytes back");
            assert!(names(&d).is_empty());
        }
    }

    #[test]
    fn a_sealed_run_of_another_key_does_not_open() {
        let d = Shared::default();
        let s = DiskSpill::in_temp(d.clone(), sealed_temp(CipherMode::Gcm));
        let run = s.write(b"secret rows").unwrap();
        let other = DiskSpill::in_temp(d.clone(), {
            let ring = crate::at_rest::ring(&[8; crate::at_rest::KEY_LEN], CipherMode::Gcm);
            Arc::new(TempStore::new(PathBuf::from("tmp"), PathBuf::from("."), Some(ring)))
        });
        assert!(other.read(run, 0, 6).is_err());
        assert_eq!(s.read(run, 0, 6).unwrap(), b"secret");
    }

    #[test]
    fn the_spill_stops_under_fifteen_percent_free_or_past_a_quarter_of_the_volume() {
        let space = Space { free: 500, total: 1_000 };
        assert!(room(space, 0, 100).is_ok());
        // With 300 free, the floor comes before the quarter (250).
        let tight = Space { free: 300, total: 1_000 };
        assert!(room(tight, 0, 150).is_ok(), "exactly 15 % free is still room");
        let floor = room(tight, 0, 151).unwrap_err();
        assert!(floor.contains("under 15%"), "under 15 % free: {floor}");
        assert!(room(space, 200, 50).is_ok(), "250 is a quarter");
        let quarter = room(space, 200, 51).unwrap_err();
        assert!(quarter.contains("quarter"), "{quarter}");
        assert!(room(Space { free: 0, total: 0 }, 0, 1).is_err(), "no volume, no room");
    }

    #[test]
    fn between_two_measures_the_store_takes_its_own_writes_off_the_free_space() {
        let temp = TempStore::new(PathBuf::from("tmp"), PathBuf::from("."), None);
        assert!(temp.needs_space(), "never measured");
        assert!(temp.check(u64::MAX).is_ok(), "nothing to go by yet");
        temp.measured(Space { free: 1_000, total: 4_000 });
        assert!(!temp.needs_space());
        temp.add_held(400);
        // 600 free of 4,000 is 15 %; 400 held of a 1,000 quarter.
        assert!(temp.check(0).is_ok());
        assert!(temp.check(1).is_err(), "the store's own 400 bytes came off the free space");
        temp.add_held(SPACE_EVERY_BYTES);
        assert!(temp.needs_space(), "grown enough to measure again");
        temp.sub_held(u64::MAX);
        assert_eq!(temp.held(), 0);
        assert!(temp.next_file() >= SQL_FILES_FROM);
    }
}
