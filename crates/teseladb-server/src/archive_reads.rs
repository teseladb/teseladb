//! The files the MQL reads of released windows take from the archive store (025 FR-063, FR-064, T157).
//!
//! A read of a collection with released entries ([`teseladb_wire::archive_reads`]) asks this node's
//! [`ArchiveFiles`] for the rows of a file: its `_key` and `_doc` columns in key order. The objects never change
//! (each name holds its range, mark and sequence), so the node keeps the rows it read, up to [`CACHE_BYTES`]; a
//! store that does not answer fails the read that needed the file with `HostUnreachable`, which drivers retry,
//! and names the object and the store's error, never a credential.
//!
//! Every operation on the store leaves the core (security review R54): from an engine thread (a command's, a SQL
//! fragment's) it runs on one of the process's threads that are not shards while the engine thread parks
//! ([`teseladb_io::engine::wait::off_shard`]), so a slow store holds that statement alone, never the core's other
//! work; any other thread that is not a shard runs it itself. The node keeps up to [`MOST_IDLE_STORES`] opened stores
//! (their TLS client, the system's authorities read once and their credentials) and reuses them, instead of opening
//! one for each range a scan reads.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use teseladb_objstore::client::{ObjError, Op, Reply};
use teseladb_wire::archive_reads::{
    FileEntries, FileRows, ReleasedFile, damaged_file, unreachable_store,
};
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
}

impl Kept {
    /// Drops what was kept of the objects `forgotten` says, and its bytes.
    fn drop_objects(&mut self, forgotten: impl Fn(&str) -> bool) {
        let mut freed = 0;
        self.files.retain(|object, rows| {
            let keep = !forgotten(object);
            if !keep {
                freed += rows.iter().map(|(k, d)| k.len() + d.len()).sum::<usize>();
            }
            keep
        });
        self.entries.retain(|(object, _), entries| {
            let keep = !forgotten(object);
            if !keep {
                freed += entries.iter().map(|(k, v, d)| k.len() + v.len() + d.len()).sum::<usize>();
            }
            keep
        });
        self.bytes = self.bytes.saturating_sub(freed);
    }
}

/// The stores of the process's nodes, each once it is made ([`ArchiveFiles::new`]), which [`forget_store`] and
/// [`forget_objects`] reach; a store dropped leaves its slot to be cleared.
static LIVE: Mutex<Vec<std::sync::Weak<ArchiveFiles>>> = Mutex::new(Vec::new());

/// The live stores of the process whose URL is `url`.
fn live(url: &str) -> Vec<Arc<ArchiveFiles>> {
    let mut all = LIVE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    all.retain(|w| w.strong_count() > 0);
    all.iter().filter_map(std::sync::Weak::upgrade).filter(|f| f.config.url == url).collect()
}

/// Drops the rows, the footers and the opened seals the nodes of the process kept of the store at `url`, and only
/// of it: the next read of one of its files goes to the store again (in the tests that take the store away; a
/// store of another URL keeps what it kept).
pub fn forget_store(url: &str) {
    for files in live(url) {
        files.drop_objects(|_| true);
    }
}

/// Drops what the nodes of the process kept of the objects `objects` of the store at `url`, as after the archive
/// job deleted them: their names are never used again, so this only frees what was kept.
pub fn forget_objects(url: &str, objects: &[String]) {
    if objects.is_empty() {
        return;
    }
    for files in live(url) {
        files.drop_objects(|o| objects.iter().any(|x| x == o));
    }
}

/// The kept rows of `m`.
fn kept(m: &Mutex<Kept>) -> std::sync::MutexGuard<'_, Kept> {
    lock(m)
}

/// The error of a read whose file the store says it does not have: `DataCorruptionDetected`
/// (347), which drivers do not retry; only a store that does not answer is `HostUnreachable` (6).
fn missing_object(object: &str) -> CommandError {
    damaged_file(object, "the store has no such object")
}

/// The most bytes of the footers and page indexes of files the node keeps for the SQL scans of the archive (025
/// FR-067): each piece of a fragment opens the files of its read, and without them would read their footers again.
pub const FOOTER_CACHE_BYTES: usize = 64 * 1024 * 1024;

/// The most objects whose seal the node keeps opened ([`ArchiveFiles::range`]); past it they are opened again.
const MOST_OPENED: usize = 4096;

/// An object of the store as its manifest entry names it: its bytes in the store and the checksum of its documents.
/// An object written again under the same name (a store restored, a job that ran twice) has another checksum or
/// length, so nothing kept of the old one is taken for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Stored {
    /// The object's bytes in the store: a sealed object is longer than its file.
    pub bytes: u64,
    /// The checksum of its documents, as the manifest has it.
    pub checksum: u64,
}

impl Stored {
    /// The object of `file`, a manifest's released entry.
    #[must_use]
    pub fn of(file: &ReleasedFile) -> Stored {
        Stored { bytes: file.bytes, checksum: file.checksum }
    }
}

/// The key of a kept range: the object, which of its versions, where the range starts and its length.
type FooterKey = (String, Stored, u64, u32);

/// The byte ranges of files' footers and page indexes the node read, by object and version, offset and length,
/// least recently used first out.
#[derive(Default)]
struct Footers {
    ranges: HashMap<FooterKey, (Arc<Vec<u8>>, u64)>,
    bytes: usize,
    tick: u64,
    hits: u64,
    misses: u64,
}

impl Footers {
    fn get(&mut self, key: &FooterKey) -> Option<Arc<Vec<u8>>> {
        self.tick += 1;
        let tick = self.tick;
        match self.ranges.get_mut(key) {
            Some((bytes, used)) => {
                *used = tick;
                self.hits += 1;
                Some(Arc::clone(bytes))
            }
            None => {
                self.misses += 1;
                None
            }
        }
    }

    fn put(&mut self, key: FooterKey, bytes: Arc<Vec<u8>>) {
        if bytes.len() > FOOTER_CACHE_BYTES {
            return;
        }
        self.tick += 1;
        self.bytes += bytes.len();
        if let Some((old, _)) = self.ranges.insert(key, (bytes, self.tick)) {
            self.bytes -= old.len();
        }
        while self.bytes > FOOTER_CACHE_BYTES {
            let Some(oldest) =
                self.ranges.iter().min_by_key(|(_, (_, used))| *used).map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some((gone, _)) = self.ranges.remove(&oldest) {
                self.bytes -= gone.len();
            }
        }
    }

    /// Drops the ranges of the objects `forgotten` says. The counters of hits and misses go on: `serverStatus`
    /// shows them since the process started.
    fn drop_objects(&mut self, forgotten: impl Fn(&str) -> bool) {
        let mut freed = 0;
        self.ranges.retain(|(object, ..), (bytes, _)| {
            let keep = !forgotten(object);
            if !keep {
                freed += bytes.len();
            }
            keep
        });
        self.bytes = self.bytes.saturating_sub(freed);
    }
}

/// The seal of an object as the node opened it: `None` for an object in clear.
type Seal = Option<Arc<teseladb_parquet::crypt::Opened>>;

/// The seals the node opened, by object and version.
#[derive(Default)]
struct Seals {
    opened: HashMap<(String, Stored), Seal>,
}

/// The most opened stores the node keeps between two operations: one per operation running at once, up to this.
pub const MOST_IDLE_STORES: usize = 8;

/// What one operation on the store gave: the store to keep, whether it was opened for it, and the store's reply.
type Ran = (Option<ArchiveStore>, bool, Result<Reply, ObjError>);

/// Runs `op` on `store`, or on a store of `url` opened for it (`insecure`, `fips` as the node's).
fn run_on(store: Option<ArchiveStore>, (url, insecure, fips): (&str, bool, bool), op: Op) -> Ran {
    let (mut store, opened) = match store {
        Some(store) => (store, false),
        None => match ArchiveStore::open(url, insecure, fips) {
            Ok(store) => (store, true),
            Err(_) => {
                let failed = ObjError::Transient("the store does not open".to_owned());
                return (None, false, Err(failed));
            }
        },
    };
    let reply = store.run(op);
    (Some(store), opened, reply)
}

/// The store of the reads of released windows and the files they took.
pub struct ArchiveFiles {
    config: ArchiveConfig,
    kept: Mutex<Kept>,
    footers: Mutex<Footers>,
    seals: Mutex<Seals>,
    /// Opened stores between two operations, at most [`MOST_IDLE_STORES`].
    idle: Mutex<Vec<ArchiveStore>>,
    /// The stores opened since the node started.
    opened: AtomicU64,
}

fn lock_idle(m: &Mutex<Vec<ArchiveStore>>) -> std::sync::MutexGuard<'_, Vec<ArchiveStore>> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn lock(m: &Mutex<Kept>) -> std::sync::MutexGuard<'_, Kept> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn lock_footers(m: &Mutex<Footers>) -> std::sync::MutexGuard<'_, Footers> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn lock_seals(m: &Mutex<Seals>) -> std::sync::MutexGuard<'_, Seals> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl std::fmt::Debug for ArchiveFiles {
    /// The store's place is a URL without credentials; the rows are not shown.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ArchiveFiles").field("kept_bytes", &lock(&self.kept).bytes).finish()
    }
}

impl ArchiveFiles {
    /// The files of the store of `config`, which [`forget_store`] and [`forget_objects`] of its URL reach.
    #[must_use]
    pub fn new(config: ArchiveConfig) -> Arc<ArchiveFiles> {
        let files = Arc::new(ArchiveFiles {
            config,
            kept: Mutex::new(Kept::default()),
            footers: Mutex::new(Footers::default()),
            seals: Mutex::new(Seals::default()),
            idle: Mutex::new(Vec::new()),
            opened: AtomicU64::new(0),
        });
        let mut all = LIVE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        all.retain(|w| w.strong_count() > 0);
        all.push(Arc::downgrade(&files));
        files
    }

    /// Drops the rows, footers and seals kept of the objects `forgotten` says.
    fn drop_objects(&self, forgotten: impl Fn(&str) -> bool) {
        kept(&self.kept).drop_objects(&forgotten);
        lock_footers(&self.footers).drop_objects(&forgotten);
        lock_seals(&self.seals).opened.retain(|(object, _), _| !forgotten(object));
    }

    /// The stores this node opened for its reads since it started: one per operation running at once, not one per
    /// operation.
    #[must_use]
    pub fn stores_opened(&self) -> u64 {
        self.opened.load(Ordering::Relaxed)
    }

    /// Runs `op` on a store of the node's pool (opened when none is idle), off the core: from an engine thread on a
    /// thread that is not a shard while the engine thread parks, from a thread that is not a shard itself. A task of
    /// a shard that is not an engine thread cannot wait for anything in a call that returns its answer: the SQL
    /// scans hand their reads off before they come here (`sql_released::ArchiveFetch`, which yields until the
    /// offloaded read resolves); the MQL reads of released windows are synchronous calls of the command's backend,
    /// which run in engine threads, and a shard's task that still calls one runs it here, on the core (a bucket's
    /// request then fails: the engine's connections refuse a task of a shard, `outbound::ON_SHARD`).
    fn run_op(&self, op: Op) -> Result<Reply, ObjError> {
        use teseladb_io::engine::wait;
        let idle = lock_idle(&self.idle).pop();
        let c = &self.config;
        let (url, insecure, fips) = (c.url.clone(), c.insecure, c.fips);
        let shard_task = wait::this_shard().is_some() && !wait::in_engine_thread();
        let (store, opened, reply) = if shard_task {
            run_on(idle, (&url, insecure, fips), op)
        } else {
            wait::off_shard(move || run_on(idle, (&url, insecure, fips), op)).map_err(|e| {
                ObjError::Transient(format!("the store's operation did not run off the core: {e}"))
            })?
        };
        if opened {
            self.opened.fetch_add(1, Ordering::Relaxed);
        }
        if let Some(store) = store {
            let mut idle = lock_idle(&self.idle);
            if idle.len() < MOST_IDLE_STORES {
                idle.push(store);
            }
        }
        reply
    }

    /// Whether this node encrypts at rest without a PKI to share the archive keys with the other
    /// nodes (`crate::archive_keys::UNSHARED`).
    #[must_use]
    pub fn keys_unshared(&self) -> bool {
        self.config.encryption.is_some() && self.config.shared.is_none()
    }

    /// The node's archive configuration: its rings and the keys it took, shared with its job.
    #[must_use]
    pub fn config(&self) -> &ArchiveConfig {
        &self.config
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
        file: &ReleasedFile,
        prefix: &[u8],
        rules: &teseladb_wire::commands::mutation::Rules,
    ) -> Result<FileEntries, CommandError> {
        let name = (file.object.clone(), prefix.to_vec());
        if let Some(entries) = kept(&self.kept).entries.get(&name) {
            return Ok(Arc::clone(entries));
        }
        let rows = self.rows(file)?;
        let entries = teseladb_wire::archive_reads::file_entries(rules, prefix, &rows)?;
        let size: usize = entries.iter().map(|(k, v, d)| k.len() + v.len() + d.len()).sum();
        let entries: FileEntries = Arc::new(entries);
        let mut held = kept(&self.kept);
        if held.bytes + size > CACHE_BYTES {
            *held = Kept::default();
        }
        if size <= CACHE_BYTES {
            held.bytes += size;
            held.entries.insert(name, Arc::clone(&entries));
        }
        Ok(entries)
    }

    /// Whether object `object`, of `len` bytes, may hold the row of `key`, as the Bloom filters
    /// of its `_key` column say (`teseladb_sql::archive::file::may_hold_key`): only its footer and
    /// filters are read, by ranges. A file whose rows the node keeps is searched instead. An
    /// object whose footer does not read by ranges (a sealed one, encryption at rest, whose ranges
    /// would need its chunks opened, or a damaged one) is taken as one that may: the read of its
    /// rows then opens and checks it whole.
    ///
    /// # Errors
    ///
    /// [`unreachable_store`] when the store does not answer, [`damaged_file`] when it has no such
    /// object.
    pub fn may_hold(&self, object: &str, len: u64, key: &[u8]) -> Result<bool, CommandError> {
        if kept(&self.kept).files.contains_key(object) {
            return Ok(true);
        }
        // The store's error, kept apart from the file's so that each maps to its own code.
        let mut failed: Option<CommandError> = None;
        let mut fetch = |r: std::ops::Range<u64>| {
            let op = Op::Get { key: object.to_owned(), range: Some((r.start, r.end)) };
            match self.run_op(op) {
                Ok(Reply::Bytes(bytes)) => Ok(bytes),
                Ok(Reply::Missing) => {
                    failed = Some(missing_object(object));
                    Err(teseladb_sql::archive::ArchiveError::File("no object".into()))
                }
                Ok(_) => {
                    failed = Some(unreachable_store(object, "the store answered wrong"));
                    Err(teseladb_sql::archive::ArchiveError::File("the store".into()))
                }
                Err(e) => {
                    failed = Some(unreachable_store(object, &e.to_string()));
                    Err(teseladb_sql::archive::ArchiveError::File("the store".into()))
                }
            }
        };
        let found = teseladb_sql::archive::file::may_hold_key(len, key, &mut fetch);
        match (found, failed) {
            (Ok(may), _) => Ok(may),
            // The store's own failure is the one the reader hears, not the file's that followed from it.
            (Err(_), Some(e)) => Err(e),
            // A filter of the file that does not read cannot rule the key out: the file is read, and that read says
            // what is wrong with it; the log keeps why its filter was passed over.
            (Err(e), None) => {
                crate::log::defer_failure(
                    crate::log::Level::Debug,
                    "The key filter of an archived file could not be read",
                    &e,
                );
                Ok(true)
            }
        }
    }

    /// The bytes `[start, end)` of object `object` as the store has them.
    fn stored_range(&self, object: &str, start: u64, end: u64) -> Result<Vec<u8>, CommandError> {
        match self.run_op(Op::Get { key: object.to_owned(), range: Some((start, end)) }) {
            Ok(Reply::Bytes(bytes)) => Ok(bytes),
            Ok(Reply::Missing) => Err(missing_object(object)),
            Ok(_) => Err(unreachable_store(object, "the store answered wrong")),
            Err(e) => Err(unreachable_store(object, &e.to_string())),
        }
    }

    /// The seal of object `object` of `stored` bytes in the store, opened with the node's ring or the cluster's
    /// archive key its header names: `None` for an object in clear. The seal (header · chunks of
    /// [`teseladb_parquet::crypt::CHUNK_BYTES`] each sealed apart · tail) opens chunk by chunk, so a range of the plain
    /// file is read and authenticated from the chunks it touches alone.
    ///
    /// # Errors
    ///
    /// As [`ArchiveFiles::rows`]: a key this node has not taken yet is [`unreachable_store`] (retryable), a seal
    /// that does not open [`damaged_file`].
    fn seal(&self, object: &str, version: Stored) -> Result<Seal, CommandError> {
        use teseladb_parquet::crypt::{HEADER_LEN, Opened, edges, key_id};
        let name = (object.to_owned(), version);
        if let Some(seal) = lock_seals(&self.seals).opened.get(&name) {
            return Ok(seal.clone());
        }
        let stored = version.bytes;
        let seal = match edges(stored) {
            // Shorter than a header and a tail: not sealed.
            Err(_) => None,
            Ok((head, tail)) => {
                let header = self.stored_range(object, head.start, head.end)?;
                match key_id(&header) {
                    Err(_) => None,
                    Ok(id) => {
                        let c = &self.config;
                        let ring = match id {
                            0 => c.encryption.clone(),
                            id => c.keys.ring(id),
                        };
                        let ring = ring.ok_or_else(|| {
                            unreachable_store(object, &format!("archive key {id} not taken yet"))
                        })?;
                        let tail = self.stored_range(object, tail.start, tail.end)?;
                        let header = header.get(..HEADER_LEN).unwrap_or(&header);
                        let opened = Opened::new(&ring.0, object.as_bytes(), stored, header, &tail)
                            .map_err(|e| damaged_file(object, &e.to_string()))?;
                        Some(Arc::new(opened))
                    }
                }
            }
        };
        let mut seals = lock_seals(&self.seals);
        if seals.opened.len() >= MOST_OPENED {
            seals.opened.clear();
        }
        seals.opened.insert(name, seal.clone());
        Ok(seal)
    }

    /// The bytes of the plain file of object `object`, of `version` in the store: the file a SQL scan reads by
    /// ranges ([`ArchiveFiles::range`]).
    ///
    /// # Errors
    ///
    /// As [`ArchiveFiles::range`].
    pub fn plain_len(&self, object: &str, version: Stored) -> Result<u64, CommandError> {
        Ok(self.seal(object, version)?.map_or(version.bytes, |s| s.plain_len()))
    }

    /// `len` bytes of the plain file of object `object` (of `version` in the store) from byte `offset`: what a SQL
    /// fragment's scan of the file asks for, its footer, page index, Bloom filters and column chunks (025 FR-067).
    /// A sealed object's range is read from the chunks it touches and authenticated. The ranges of a footer and a
    /// page index (`metadata`) are kept node-wide by object and version, least recently used out past
    /// [`FOOTER_CACHE_BYTES`], until [`forget_store`] or [`forget_objects`]: an object written again under its name
    /// is another version.
    ///
    /// # Errors
    ///
    /// [`unreachable_store`] when the store does not open or answer, [`damaged_file`] when it has no such object or
    /// a chunk does not authenticate.
    pub fn range(
        &self,
        object: &str,
        (offset, len): (u64, u32),
        version: Stored,
        metadata: bool,
    ) -> Result<Vec<u8>, CommandError> {
        let key = (object.to_owned(), version, offset, len);
        if metadata && let Some(bytes) = lock_footers(&self.footers).get(&key) {
            return Ok(bytes.as_ref().clone());
        }
        let end = offset.saturating_add(u64::from(len));
        let bytes = match self.seal(object, version)? {
            None => self.stored_range(object, offset, end)?,
            Some(seal) => {
                let sealed = seal.encrypted_range(offset..end);
                let chunks = self.stored_range(object, sealed.start, sealed.end)?;
                seal.read(offset..end, sealed.start, &chunks)
                    .map_err(|e| damaged_file(object, &e.to_string()))?
                    .to_vec()
            }
        };
        if metadata {
            lock_footers(&self.footers).put(key, Arc::new(bytes.clone()));
        }
        Ok(bytes)
    }

    /// The node's cache of footers and page indexes, for `serverStatus.archive.footerCache`: its ranges, bytes, and
    /// the reads it answered and missed.
    #[must_use]
    pub fn footer_cache_document(&self) -> teseladb_bson::Document {
        let f = lock_footers(&self.footers);
        let n = |v: u64| i64::try_from(v).unwrap_or(i64::MAX);
        teseladb_bson::Document::new()
            .with("entries", n(f.ranges.len() as u64))
            .with("bytes", n(f.bytes as u64))
            .with("limitBytes", n(FOOTER_CACHE_BYTES as u64))
            .with("hits", n(f.hits))
            .with("misses", n(f.misses))
    }

    /// The rows of the object of `file`, in key order, once the object is checked against the
    /// manifest entry: its rows and the checksum of its documents.
    ///
    /// # Errors
    ///
    /// [`unreachable_store`] when the store does not open or answer, [`damaged_file`] when the object does not
    /// open with the node's ring, does not read, or is not the one the manifest entry names.
    pub fn rows(&self, file: &ReleasedFile) -> Result<FileRows, CommandError> {
        let object = file.object.as_str();
        if let Some(rows) = kept(&self.kept).files.get(object) {
            return Ok(Arc::clone(rows));
        }
        let c = &self.config;
        let bytes = match self.run_op(Op::Get { key: object.to_owned(), range: None }) {
            Ok(Reply::Bytes(bytes)) => bytes,
            // The manifest names it and the store answers that it does not have it: lost, not
            // a store that does not answer (decision of 30-11-2026).
            Ok(Reply::Missing) => return Err(missing_object(object)),
            Ok(_) => return Err(unreachable_store(object, "the store answered wrong")),
            Err(e) => return Err(unreachable_store(object, &e.to_string())),
        };
        let plain =
            match crate::at_rest::open_archived(&c.keys, c.encryption.as_ref(), object, &bytes) {
                Ok(plain) => plain,
                // A key this node has not taken yet (its job takes them each pass): retryable.
                Err(e @ crate::at_rest::OpenError::NoKey(_)) => {
                    return Err(unreachable_store(object, &e.to_string()));
                }
                Err(e @ crate::at_rest::OpenError::Damaged(_)) => {
                    return Err(damaged_file(object, &e.to_string()));
                }
            };
        let expected =
            teseladb_sql::archive::file::Expected { rows: file.rows, checksum: file.checksum };
        let rows = teseladb_sql::archive::file::key_rows(&plain, expected)
            .map_err(|e| damaged_file(object, &e.to_string()))?;
        let size: usize = rows.iter().map(|(k, d)| k.len() + d.len()).sum();
        let rows: FileRows = Arc::new(rows);
        let mut held = kept(&self.kept);
        if held.bytes + size > CACHE_BYTES {
            *held = Kept::default();
        }
        if size <= CACHE_BYTES {
            held.bytes += size;
            held.files.insert(object.to_owned(), Arc::clone(&rows));
        }
        Ok(rows)
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use std::rc::Rc;

    use teseladb_objstore::client::Op;
    use teseladb_sql::archive::file::{FileHeader, FileLayout, WrittenFile, write_file};
    use teseladb_sql::schema::{Source, SqlSchema};

    use super::*;

    /// A file of `n` documents `{_id: i}`, keys `k·i`.
    fn file(n: i32) -> WrittenFile {
        let table = SqlSchema::new(Vec::new(), Source::Sampled).table_schema();
        let fields: Vec<teseladb_columns::datatypes::Field> =
            table.fields().iter().map(|f| f.as_ref().clone().with_nullable(true)).collect();
        let schema = Rc::new(teseladb_columns::datatypes::Schema::new(fields));
        let rows = (0..n)
            .map(|i| teseladb_sql::archive::file::ArchiveRow {
                key: vec![b'k', u8::try_from(i).unwrap_or(u8::MAX)],
                doc: teseladb_bson::Document::new()
                    .with("_id", teseladb_bson::Value::Int32(i))
                    .to_bytes()
                    .unwrap(),
            })
            .collect();
        let header = FileHeader {
            mark: teseladb_keys::Hlc { physical: 1, logical: 0 },
            span: (b"k".to_vec(), Vec::new()),
            collection: 1,
            schema_version: 0,
            field: "at".into(),
        };
        write_file(&schema, &header, rows, FileLayout::default()).unwrap()
    }

    fn released(object: &str, written: &WrittenFile) -> ReleasedFile {
        ReleasedFile {
            object: object.to_owned(),
            span: (b"k".to_vec(), Vec::new()),
            window: (0, 1),
            mark: teseladb_hlc::Hlc { physical: 1, logical: 0 },
            bytes: written.bytes.len() as u64,
            rows: written.rows,
            checksum: written.checksum,
        }
    }

    /// Security review R54: the reads of a node take an opened store from its pool, not one each: the ranges of a
    /// scan and a whole file read one after another open the store once.
    #[test]
    fn the_reads_of_a_node_reuse_one_opened_store() {
        let dir = std::env::temp_dir()
            .join(format!("teseladb-archive-reads-pool-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let url = format!("file://{}", dir.display());
        let mut store = ArchiveStore::open(&url, false, false).unwrap();
        let written = file(5);
        store
            .run(Op::Put { key: "c/1/pooled.parquet".into(), body: written.bytes.clone() })
            .unwrap();
        let files =
            ArchiveFiles::new(ArchiveConfig { url: url.clone(), ..ArchiveConfig::default() });
        let stored = Stored::of(&released("c/1/pooled.parquet", &written));

        for offset in 0..10_u64 {
            let bytes = files.range("c/1/pooled.parquet", (offset, 4), stored, false).unwrap();
            assert_eq!(bytes.len(), 4);
        }
        crate::archive_reads::forget_store(&url);
        let rows = files.rows(&released("c/1/pooled.parquet", &written)).unwrap();

        assert_eq!(rows.len(), 5);
        assert_eq!(files.stores_opened(), 1, "one store for every read, one after another");
        assert!(lock_idle(&files.idle).len() <= MOST_IDLE_STORES);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// contracts/archive.md, «Objetos» and «Lecturas»: the node checks an object against its
    /// manifest entry before it gives (and keeps) its rows. An object that reads but is not the
    /// entry's (another file under its name: fewer rows, other documents) fails with
    /// `DataCorruptionDetected` (347), never giving fewer rows.
    #[test]
    fn an_object_that_is_not_its_manifest_entrys_fails_the_read_with_347() {
        let dir = std::env::temp_dir()
            .join(format!("teseladb-archive-reads-check-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let url = format!("file://{}", dir.display());
        let mut store = ArchiveStore::open(&url, false, false).unwrap();
        let (whole, short) = (file(5), file(4));
        let put = |store: &mut ArchiveStore, key: &str, body: &[u8]| {
            store.run(Op::Put { key: key.into(), body: body.to_vec() }).unwrap();
        };
        put(&mut store, "c/1/whole.parquet", &whole.bytes);
        // The entry names five rows; the object under its name holds four.
        put(&mut store, "c/1/short.parquet", &short.bytes);
        let files =
            ArchiveFiles::new(ArchiveConfig { url: url.clone(), ..ArchiveConfig::default() });

        let rows = files.rows(&released("c/1/whole.parquet", &whole)).unwrap();
        assert_eq!(rows.len(), 5);
        let e = files.rows(&released("c/1/short.parquet", &whole)).unwrap_err();
        assert_eq!(e.code.code, 347, "{e:?}");
        let mut other = released("c/1/whole.parquet", &whole);
        other.checksum ^= 1;
        forget_store(&url);
        let e = files.rows(&other).unwrap_err();
        assert_eq!(e.code.code, 347, "{e:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 025 FR-067 (T240): a SQL scan reads a sealed object by ranges of its plain file, each from the chunks it
    /// touches, authenticated: the same bytes as the plain file's, across a chunk's end too; a changed chunk fails
    /// with 347. The footers' ranges are kept: a second read of one is a hit.
    #[test]
    fn a_sealed_object_is_read_by_ranges_of_its_file_and_its_footers_are_kept() {
        use teseladb_crypto::at_rest::CipherMode;
        let dir = std::env::temp_dir()
            .join(format!("teseladb-archive-reads-ranges-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let url = format!("file://{}", dir.display());
        let mut store = ArchiveStore::open(&url, false, false).unwrap();
        let ring = crate::at_rest::ring(&[7; 32], CipherMode::Gcm);
        let chunk = teseladb_parquet::crypt::CHUNK_BYTES;
        let plain: Vec<u8> = (0..chunk * 2 + chunk / 2).map(|i| (i % 251) as u8).collect();
        let name = "c/1/s.parquet.sealed";
        let sealed = crate::at_rest::seal_object(&ring, name, &plain).unwrap();
        store.run(Op::Put { key: name.into(), body: sealed.clone() }).unwrap();
        let config =
            ArchiveConfig { url: url.clone(), encryption: Some(ring), ..ArchiveConfig::default() };
        let files = ArchiveFiles::new(config);
        let stored = Stored { bytes: sealed.len() as u64, checksum: 11 };

        assert_eq!(files.plain_len(name, stored).unwrap(), plain.len() as u64);
        let edge = chunk as u64 - 10;
        for (offset, len) in [(0_u64, 100_u32), (edge, 20), (plain.len() as u64 - 8, 8)] {
            let got = files.range(name, (offset, len), stored, false).unwrap();
            let from = usize::try_from(offset).unwrap();
            assert_eq!(got, plain[from..from + len as usize], "{offset}+{len}");
        }
        // A footer's range: read once from the store, then kept.
        let tail = (plain.len() as u64 - 64, 64_u32);
        let first = files.range(name, tail, stored, true).unwrap();
        let again = files.range(name, tail, stored, true).unwrap();
        assert_eq!(first, again);
        let cache = files.footer_cache_document();
        assert_eq!(cache.get("hits"), Some(&teseladb_bson::Value::Int64(1)), "{cache:?}");
        assert_eq!(cache.get("entries"), Some(&teseladb_bson::Value::Int64(1)), "{cache:?}");

        // A chunk changed in the store: its ranges do not authenticate.
        let mut changed = sealed;
        let at = changed.len() / 2;
        changed[at] ^= 1;
        let other = "c/1/t.parquet.sealed";
        store.run(Op::Put { key: other.into(), body: changed }).unwrap();
        let e = files.range(other, (chunk as u64, 100), stored, false);
        assert!(e.is_err_and(|e| e.code.code == 347));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An object written again under its name, as its manifest entry names it (another checksum), never takes the
    /// footer kept of the one before; [`forget_store`] drops the footers and the opened seals with the rows.
    #[test]
    fn a_footer_kept_is_of_one_version_of_its_object_and_forget_drops_it() {
        let dir = std::env::temp_dir()
            .join(format!("teseladb-archive-reads-versions-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let url = format!("file://{}", dir.display());
        let mut store = ArchiveStore::open(&url, false, false).unwrap();
        let name = "c/1/v.parquet";
        let put = |store: &mut ArchiveStore, body: Vec<u8>| {
            store.run(Op::Put { key: name.into(), body }).unwrap();
        };
        put(&mut store, vec![1; 256]);
        let files =
            ArchiveFiles::new(ArchiveConfig { url: url.clone(), ..ArchiveConfig::default() });
        let old = Stored { bytes: 256, checksum: 1 };
        assert_eq!(files.range(name, (192, 64), old, true).unwrap(), vec![1; 64]);

        // Written again: same name and length, another checksum.
        put(&mut store, vec![2; 256]);
        let new = Stored { bytes: 256, checksum: 2 };
        assert_eq!(
            files.range(name, (192, 64), new, true).unwrap(),
            vec![2; 64],
            "another version"
        );

        assert_eq!(lock_seals(&files.seals).opened.len(), 2, "a seal looked up for each version");

        forget_store(&url);
        assert!(lock_seals(&files.seals).opened.is_empty(), "the seals opened before were dropped");
        assert_eq!(files.range(name, (192, 64), old, true).unwrap(), vec![2; 64], "read again");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// [`forget_store`] and [`forget_objects`] drop what the stores of their URL kept, and only that: another
    /// store, or another object of the same store, keeps its footers. Each store here has a URL of its own, so the
    /// tests that run beside this one never see their entries dropped.
    #[test]
    fn forgetting_a_store_or_its_objects_leaves_the_other_stores_and_objects_kept() {
        let url =
            |n: &str| format!("file:///teseladb-archive-reads-forget-{n}-{}", std::process::id());
        let (a, b) = (url("a"), url("b"));
        let one = ArchiveFiles::new(ArchiveConfig { url: a.clone(), ..ArchiveConfig::default() });
        let two = ArchiveFiles::new(ArchiveConfig { url: b.clone(), ..ArchiveConfig::default() });
        let version = Stored { bytes: 1, checksum: 1 };
        for (files, objects) in [(&one, ["x", "y"]), (&two, ["x", "y"])] {
            for object in objects {
                let key = (object.to_owned(), version, 0_u64, 1_u32);
                lock_footers(&files.footers).put(key, Arc::new(vec![1]));
                lock_seals(&files.seals).opened.insert((object.to_owned(), version), None);
            }
        }
        let kept = |files: &ArchiveFiles, object: &str| {
            lock_footers(&files.footers).ranges.contains_key(&(object.to_owned(), version, 0, 1))
        };

        forget_objects(&a, &["x".to_owned()]);

        assert!(!kept(&one, "x") && kept(&one, "y"), "only the object forgotten");
        assert!(kept(&two, "x") && kept(&two, "y"), "another store keeps its own");
        assert_eq!(lock_footers(&one.footers).bytes, 1);

        forget_store(&a);

        assert!(!kept(&one, "y") && lock_seals(&one.seals).opened.is_empty());
        assert!(kept(&two, "x") && lock_seals(&two.seals).opened.len() == 2);
    }

    #[test]
    fn a_footer_dropped_keeps_the_counters_of_hits_and_misses() {
        let mut footers = Footers::default();
        let key = (String::from("o"), Stored { bytes: 1, checksum: 1 }, 0_u64, 1_u32);
        footers.put(key.clone(), Arc::new(vec![1]));
        assert!(footers.get(&key).is_some());

        footers.drop_objects(|_| true);

        assert!(footers.get(&key).is_none());
        assert_eq!((footers.hits, footers.misses, footers.bytes), (1, 1, 0));
    }

    #[test]
    fn the_footers_kept_go_least_recently_used_first_past_their_bytes() {
        let mut footers = Footers::default();
        let third = FOOTER_CACHE_BYTES / 3 + 1;
        let key = |n: u64| (format!("o{n}"), Stored { bytes: n, checksum: n }, n, 1_u32);
        footers.put(key(1), Arc::new(vec![1; third]));
        footers.put(key(2), Arc::new(vec![2; third]));
        // The first is used again: the second is the least recently used.
        assert!(footers.get(&key(1)).is_some());
        footers.put(key(3), Arc::new(vec![3; third]));
        assert!(footers.bytes <= FOOTER_CACHE_BYTES);
        assert!(footers.get(&key(2)).is_none(), "the least recently used went out");
        assert!(footers.get(&key(1)).is_some() && footers.get(&key(3)).is_some());
        assert_eq!((footers.hits, footers.misses), (3, 1));
        // A range larger than the whole cache is not kept.
        footers.put(key(4), Arc::new(vec![4; FOOTER_CACHE_BYTES + 1]));
        assert!(footers.get(&key(4)).is_none());
    }
}
