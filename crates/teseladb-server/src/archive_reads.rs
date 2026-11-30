//! The files the MQL reads of released windows take from the archive store (025 FR-063, FR-064, T157).
//!
//! A read of a collection with released entries ([`teseladb_wire::archive_reads`]) asks this node's
//! [`ArchiveFiles`] for the rows of a file: its `_key` and `_doc` columns in key order. The objects never change
//! (each name holds its range, mark and sequence), so the node keeps the rows it read, up to [`CACHE_BYTES`]; a
//! store that does not answer fails the read that needed the file with `HostUnreachable`, which drivers retry,
//! and names the object and the store's error, never a credential.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use teseladb_objstore::client::{Op, Reply};
use teseladb_wire::archive_reads::{FileEntries, FileRows, damaged_file, unreachable_store};
use teseladb_wire::error::CommandError;

use crate::archive_job::ArchiveConfig;
use crate::objstore_io::ArchiveStore;

/// The most bytes of rows the node keeps; past it the kept files are dropped and read again when asked.
pub const CACHE_BYTES: usize = 256 * 1024 * 1024;

/// The rows a node kept, by object, and their bytes.
#[derive(Default)]
struct Kept {
    files: HashMap<String, FileRows>,
    /// The entries of an index the documents of a file give, by object and index prefix.
    entries: HashMap<(String, Vec<u8>), FileEntries>,
    bytes: usize,
    /// The [`GENERATION`] they were kept in.
    generation: u64,
}

/// Bumped by [`forget`]: rows kept in an older generation are read again.
static GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Drops the rows every node of the process kept: the next read of a file goes to the store again (after
/// objects were deleted, and in the tests that take the store away).
pub fn forget() {
    GENERATION.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
}

/// The kept rows of `m`, emptied when [`forget`] was called since they were kept.
fn kept(m: &Mutex<Kept>) -> std::sync::MutexGuard<'_, Kept> {
    let mut k = lock(m);
    let now = GENERATION.load(std::sync::atomic::Ordering::Acquire);
    if k.generation != now {
        *k = Kept { generation: now, ..Kept::default() };
    }
    k
}

/// The store of the reads of released windows and the files they took.
pub struct ArchiveFiles {
    config: ArchiveConfig,
    kept: Mutex<Kept>,
}

fn lock(m: &Mutex<Kept>) -> std::sync::MutexGuard<'_, Kept> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl std::fmt::Debug for ArchiveFiles {
    /// The store's place is a URL without credentials; the rows are not shown.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ArchiveFiles").field("kept_bytes", &lock(&self.kept).bytes).finish()
    }
}

impl ArchiveFiles {
    /// The files of the store of `config`.
    #[must_use]
    pub fn new(config: ArchiveConfig) -> ArchiveFiles {
        ArchiveFiles { config, kept: Mutex::new(Kept::default()) }
    }

    /// The entries of the index whose keys start with `prefix` that the documents of object
    /// `object` give, as inserts of them would write them with the collection's rules `rules`
    /// ([`teseladb_wire::archive_reads::file_entries`]), in key order. They are kept with the
    /// rows: the object never changes, and the index's definition cannot change while it has the
    /// same number.
    ///
    /// # Errors
    ///
    /// As [`ArchiveFiles::rows`], and a document whose entries cannot be made.
    pub fn entries(
        &self,
        object: &str,
        prefix: &[u8],
        rules: &teseladb_wire::commands::mutation::Rules,
    ) -> Result<FileEntries, CommandError> {
        let name = (object.to_owned(), prefix.to_vec());
        if let Some(entries) = kept(&self.kept).entries.get(&name) {
            return Ok(Arc::clone(entries));
        }
        let rows = self.rows(object)?;
        let entries = teseladb_wire::archive_reads::file_entries(rules, prefix, &rows)?;
        let size: usize = entries.iter().map(|(k, v, d)| k.len() + v.len() + d.len()).sum();
        let entries: FileEntries = Arc::new(entries);
        let mut held = kept(&self.kept);
        if held.bytes + size > CACHE_BYTES {
            *held = Kept { generation: held.generation, ..Kept::default() };
        }
        if size <= CACHE_BYTES {
            held.bytes += size;
            held.entries.insert(name, Arc::clone(&entries));
        }
        Ok(entries)
    }

    /// Whether object `object`, of `len` bytes, may hold the row of `key`, as the Bloom filters
    /// of its `_key` column say (`teseladb_sql::archive::file::may_hold_key`): only its footer and
    /// filters are read, by ranges. A file whose rows the node keeps is searched instead, and a
    /// sealed object (encryption at rest), whose ranges would need its chunks opened, is taken as
    /// one that may.
    ///
    /// # Errors
    ///
    /// As [`ArchiveFiles::rows`].
    pub fn may_hold(&self, object: &str, len: u64, key: &[u8]) -> Result<bool, CommandError> {
        if kept(&self.kept).files.contains_key(object) || self.config.encryption.is_some() {
            return Ok(true);
        }
        let c = &self.config;
        let mut store = ArchiveStore::open(&c.url, c.insecure, c.fips)
            .map_err(|_| unreachable_store(object, "the store does not open"))?;
        // The store's error, kept apart from the file's so that each maps to its own code.
        let mut failed: Option<String> = None;
        let mut fetch = |r: std::ops::Range<u64>| {
            let op = Op::Get { key: object.to_owned(), range: Some((r.start, r.end)) };
            match store.run(op) {
                Ok(Reply::Bytes(bytes)) => Ok(bytes),
                Ok(_) => {
                    failed = Some("the store answered no object".to_owned());
                    Err(teseladb_sql::archive::ArchiveError::File("no object".into()))
                }
                Err(e) => {
                    failed = Some(e.to_string());
                    Err(teseladb_sql::archive::ArchiveError::File("the store".into()))
                }
            }
        };
        let found = teseladb_sql::archive::file::may_hold_key(len, key, &mut fetch);
        match (found, failed) {
            (Ok(may), _) => Ok(may),
            (Err(_), Some(why)) => Err(unreachable_store(object, &why)),
            (Err(e), None) => Err(damaged_file(object, &e.to_string())),
        }
    }

    /// The rows of object `object`, in key order.
    ///
    /// # Errors
    ///
    /// [`unreachable_store`] when the store does not open or answer, [`damaged_file`] when the object does not
    /// open with the node's ring or does not read.
    pub fn rows(&self, object: &str) -> Result<FileRows, CommandError> {
        if let Some(rows) = kept(&self.kept).files.get(object) {
            return Ok(Arc::clone(rows));
        }
        let c = &self.config;
        let mut store = ArchiveStore::open(&c.url, c.insecure, c.fips)
            .map_err(|_| unreachable_store(object, "the store does not open"))?;
        let bytes = match store.run(Op::Get { key: object.to_owned(), range: None }) {
            Ok(Reply::Bytes(bytes)) => bytes,
            Ok(_) => return Err(unreachable_store(object, "the store answered no object")),
            Err(e) => return Err(unreachable_store(object, &e.to_string())),
        };
        let plain = match &c.encryption {
            Some(ring) => crate::at_rest::open_object(ring, object, &bytes)
                .map_err(|e| damaged_file(object, &e))?,
            None => bytes,
        };
        let rows = teseladb_sql::archive::file::key_rows(&plain)
            .map_err(|e| damaged_file(object, &e.to_string()))?;
        let size: usize = rows.iter().map(|(k, d)| k.len() + d.len()).sum();
        let rows: FileRows = Arc::new(rows);
        let mut held = kept(&self.kept);
        if held.bytes + size > CACHE_BYTES {
            *held = Kept { generation: held.generation, ..Kept::default() };
        }
        if size <= CACHE_BYTES {
            held.bytes += size;
            held.files.insert(object.to_owned(), Arc::clone(&rows));
        }
        Ok(rows)
    }
}
