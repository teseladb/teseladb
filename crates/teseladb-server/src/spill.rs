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
use std::sync::{Mutex, PoisonError};

use teseladb::engine::core::reactor::internal::at_destroy;
use teseladb_crypto::at_rest::{CipherMode, Encryption, FileKey, TRAILER_LEN, WRAPPED_KEY_LEN};
use teseladb_io::engine::disk::{DiskPlace, ShardDisk};
use teseladb_raftlog::{Disk, IoDone, IoErrno, IoOp};

/// The least free space, in percent of the data volume, a spill of the SQL leaves (FR-035).
pub const FREE_FLOOR_PERCENT: u64 = 15;
/// The temporary files hold at most this fraction of the data volume: a quarter (FR-035).
pub const TEMP_SHARE_DIVISOR: u64 = 4;
/// The bytes the temporary files may grow by before the volume's space is measured again: between
/// two measures the store takes what it wrote itself off the last one.
pub const SPACE_EVERY_BYTES: u64 = 64 << 20;
/// The first number of the files of the SQL: those of the aggregations' runs count from 0, so the
/// numbers of the two never meet on a shard's executor.
const SQL_FILES_FROM: u32 = 1 << 31;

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
    fn disk(&self) -> Result<Box<dyn Disk>, String>;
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
    fn disk(&self) -> Result<Box<dyn Disk>, String> {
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
    pub fn shard_disk(&self) -> Result<ShardDisk, String> {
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

fn failed(what: &str, errno: IoErrno) -> String {
    format!("{what} a temporary file: {errno:?}")
}

fn done(d: IoDone, what: &str) -> Result<(), String> {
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
pub fn clear(disk: &mut dyn Disk) -> Result<(), String> {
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

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_raftlog::{FileId, MemDisk};

    use super::*;

    #[test]
    fn what_a_previous_process_left_goes() {
        let mut d = MemDisk::new();
        let ops = [
            IoOp::Create { file: FileId(1), path: PathBuf::from("sql-9.tmp"), prealloc: 0 },
            IoOp::WriteAt { file: FileId(1), offset: 0, data: b"left".as_slice().into(), batch: 0 },
            IoOp::Close { file: FileId(1) },
        ];
        for op in ops {
            assert!(matches!(d.execute(op), IoDone::Ok(_)));
        }
        clear(&mut d).unwrap();
        assert!(d.list(&PathBuf::new()).unwrap_or_default().is_empty());
        clear(&mut MemDisk::new()).unwrap();
    }

    #[test]
    fn outside_an_engine_thread_the_shards_disk_is_not_there() {
        assert!(ShardSpillDisk::new(PathBuf::from("/nonexistent")).disk().is_err());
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
