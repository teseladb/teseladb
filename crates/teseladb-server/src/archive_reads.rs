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

/// The error of a read whose file the store says it does not have: `DataCorruptionDetected`
/// (347), which drivers do not retry; only a store that does not answer is `HostUnreachable` (6).
fn missing_object(object: &str) -> CommandError {
    damaged_file(object, "the store has no such object")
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
        let c = &self.config;
        let mut store = ArchiveStore::open(&c.url, c.insecure, c.fips)
            .map_err(|_| unreachable_store(object, "the store does not open"))?;
        // The store's error, kept apart from the file's so that each maps to its own code.
        let mut failed: Option<CommandError> = None;
        let mut fetch = |r: std::ops::Range<u64>| {
            let op = Op::Get { key: object.to_owned(), range: Some((r.start, r.end)) };
            match store.run(op) {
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

    /// Whether the objects of this node's store may be sealed (encryption at rest, or the cluster's archive keys):
    /// a sealed object's byte ranges are not the file's, so a SQL fragment reads its rows through
    /// [`ArchiveFiles::rows`] instead of by ranges (025 FR-064).
    #[must_use]
    pub fn seals(&self) -> bool {
        self.config.encryption.is_some() || self.config.shared.is_some()
    }

    /// `len` bytes of object `object` from byte `offset`: what a SQL fragment's scan of the file asks for, its footer,
    /// page index, Bloom filters and column chunks (025 FR-067). Not kept: each read asks the store.
    ///
    /// # Errors
    ///
    /// [`unreachable_store`] when the store does not open or answer, [`damaged_file`] when it has no such object.
    pub fn range(&self, object: &str, offset: u64, len: u32) -> Result<Vec<u8>, CommandError> {
        let c = &self.config;
        let mut store = ArchiveStore::open(&c.url, c.insecure, c.fips)
            .map_err(|_| unreachable_store(object, "the store does not open"))?;
        let range = Some((offset, offset.saturating_add(u64::from(len))));
        match store.run(Op::Get { key: object.to_owned(), range }) {
            Ok(Reply::Bytes(bytes)) => Ok(bytes),
            Ok(Reply::Missing) => Err(missing_object(object)),
            Ok(_) => Err(unreachable_store(object, "the store answered wrong")),
            Err(e) => Err(unreachable_store(object, &e.to_string())),
        }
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
        let mut store = ArchiveStore::open(&c.url, c.insecure, c.fips)
            .map_err(|_| unreachable_store(object, "the store does not open"))?;
        let bytes = match store.run(Op::Get { key: object.to_owned(), range: None }) {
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
            *held = Kept { generation: held.generation, ..Kept::default() };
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
        let files = ArchiveFiles::new(ArchiveConfig { url, ..ArchiveConfig::default() });

        let rows = files.rows(&released("c/1/whole.parquet", &whole)).unwrap();
        assert_eq!(rows.len(), 5);
        let e = files.rows(&released("c/1/short.parquet", &whole)).unwrap_err();
        assert_eq!(e.code.code, 347, "{e:?}");
        let mut other = released("c/1/whole.parquet", &whole);
        other.checksum ^= 1;
        crate::archive_reads::forget();
        let e = files.rows(&other).unwrap_err();
        assert_eq!(e.code.code, 347, "{e:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
