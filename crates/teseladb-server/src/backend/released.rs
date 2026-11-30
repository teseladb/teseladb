//! The reads of a collection whose manifest has released entries (025 FR-063, FR-064, T157): the trait's reads
//! of its documents go through [`teseladb_wire::archive_reads`], over the node's local reads and the store's
//! files ([`crate::archive_reads::ArchiveFiles`]).
//!
//! What changes on the MQL read paths, and only for such a collection: `scan`, `scan_back`, `scan_spans`,
//! `points` and the transactions' `txn_*` reads hide the local documents the files hold and merge the files'
//! documents in key order; `scan_matching` filters that union on this thread; `fetch_documents`,
//! `scatter_groups*`, `doc_count` and `doc_tally` decline, so that the caller reads the documents. For every
//! other collection each of those reads asks one flag ([`crate::routes::SharedRoutes::any_released`]) and goes
//! on as before; the archive job's own reads (a backend that waits for intents) are always local.

use teseladb_hlc::Hlc;
use teseladb_range::push::TxnView;
use teseladb_range::read::ReadConcern;
use teseladb_wire::archive_reads::{
    self, ArchiveSides, FileEntries, FileRows, IndexSides, Released, ReleasedFile, Rows,
};
use teseladb_wire::error::CommandError;

use super::ServerBackend;

/// How a read's local side reads.
#[derive(Clone, Copy)]
pub(super) enum Local<'a> {
    /// A command's read, at its mark or the latest one.
    Plain(ReadConcern),
    /// A transaction's read at its mark, with what it knows of transactions and its uncertainty window.
    Txn(Hlc, &'a TxnView, Option<Hlc>),
}

struct Sides<'a, 'b> {
    backend: &'a mut ServerBackend,
    local: Local<'b>,
}

impl ArchiveSides for Sides<'_, '_> {
    fn local(
        &mut self,
        (start, end): (&[u8], &[u8]),
        limit: usize,
        backward: bool,
    ) -> Result<Rows, CommandError> {
        let b = &mut *self.backend;
        match (self.local, backward) {
            (Local::Plain(c), false) => b.scan_stored(start, end, limit, c),
            (Local::Plain(c), true) => b.scan_back_stored(start, end, limit, c),
            (Local::Txn(at, view, window), false) => {
                b.txn_scan_stored(start, end, limit, at, view, window)
            }
            (Local::Txn(at, view, window), true) => {
                b.txn_scan_back_stored(start, end, limit, at, view, window)
            }
        }
    }

    fn file_rows(&mut self, file: &ReleasedFile) -> Result<FileRows, CommandError> {
        match self.backend.h.routes.archive_files() {
            Some(files) => files.rows(file),
            None => Err(archive_reads::unreachable_store(
                &file.object,
                "this node has no --archive-url",
            )),
        }
    }

    fn may_hold(&mut self, file: &ReleasedFile, key: &[u8]) -> Result<bool, CommandError> {
        match self.backend.h.routes.archive_files() {
            Some(files) => files.may_hold(&file.object, file.bytes, key),
            None => Err(archive_reads::unreachable_store(
                &file.object,
                "this node has no --archive-url",
            )),
        }
    }
}

/// What a read of an index's entries in a collection with released windows needs (025 T157).
pub(super) struct IndexRead {
    /// The released files, each of the whole collection.
    released: Released,
    /// `01 · tenant · collection · index` of the read's index.
    prefix: Vec<u8>,
    /// The collection's rules, its indexes among them.
    rules: teseladb_wire::commands::mutation::Rules,
    /// The released entries of the collection's documents.
    documents: Released,
}

struct IndexSidesOf<'a, 'b> {
    sides: Sides<'a, 'b>,
    prefix: Vec<u8>,
    rules: teseladb_wire::commands::mutation::Rules,
    documents: (Released, Option<Hlc>),
}

impl IndexSides for IndexSidesOf<'_, '_> {
    fn local(
        &mut self,
        span: (&[u8], &[u8]),
        limit: usize,
        backward: bool,
    ) -> Result<Rows, CommandError> {
        self.sides.local(span, limit, backward)
    }

    fn file_entries(&mut self, file: &ReleasedFile) -> Result<FileEntries, CommandError> {
        match self.sides.backend.h.routes.archive_files() {
            Some(files) => files.entries(file, &self.prefix, &self.rules),
            None => Err(archive_reads::unreachable_store(
                &file.object,
                "this node has no --archive-url",
            )),
        }
    }

    fn rewritten(&mut self, docs: &[Vec<u8>]) -> Result<Vec<bool>, CommandError> {
        let mut out = Vec::with_capacity(docs.len());
        for key in docs {
            let end = teseladb_wire::commands::point_end(key);
            let found = self.sides.local((key, &end), 1, false)?.pop();
            let (released, read) = &self.documents;
            out.push(found.is_some_and(|(k, doc)| !released.hides(&k, &doc, *read)));
        }
        Ok(out)
    }
}

impl ServerBackend {
    /// What a read of the index entries of `key` needs when its collection's manifest has
    /// released entries; one flag for any other collection.
    pub(super) fn released_index_for(
        &mut self,
        key: &[u8],
    ) -> Result<Option<IndexRead>, CommandError> {
        if self.wait_intents || !self.h.routes.any_released() {
            return Ok(None);
        }
        let catalog = self.catalog()?;
        let Some((released, prefix)) = archive_reads::released_of_index(&catalog, key)? else {
            return Ok(None);
        };
        let number = teseladb_keys::space::collection_id_of(key).unwrap_or_default();
        let Some((ns, coll)) = catalog.by_number(number) else { return Ok(None) };
        let (ns, coll) = (ns.clone(), coll.clone());
        let docs = teseladb_wire::commands::query::documents_of(&coll);
        let Some(documents) = Released::of_key(&catalog, &docs.0)? else { return Ok(None) };
        let indexes = teseladb_wire::commands::crud::index_rules(self, &coll)?;
        let rules = teseladb_wire::commands::crud::rules_of(&ns, &coll, true, None, indexes)?;
        Ok(Some(IndexRead { released, prefix, rules, documents }))
    }

    /// Whether `key` is an index entry's of a collection with released entries.
    fn released_index_key(&mut self, key: &[u8]) -> Result<bool, CommandError> {
        if self.wait_intents || !self.h.routes.any_released() {
            return Ok(false);
        }
        let catalog = self.catalog()?;
        Ok(archive_reads::released_of_index(&catalog, key)?.is_some())
    }

    /// [`archive_reads::index_scan`] of a read of an index's entries, their stored values.
    pub(super) fn released_index_scan(
        &mut self,
        read_of: IndexRead,
        span: (&[u8], &[u8], usize),
        backward: bool,
        local: Local<'_>,
    ) -> Result<Rows, CommandError> {
        let read = match local {
            Local::Plain(_) => self.plain_mark(),
            Local::Txn(at, ..) => Some(at),
        };
        let IndexRead { released, prefix, rules, documents } = read_of;
        let sides = Sides { backend: self, local };
        let mut sides = IndexSidesOf { sides, prefix, rules, documents: (documents, read) };
        archive_reads::index_scan(&mut sides, &released, read, span, backward)
    }

    /// The released entries of the collection of `key`, when its manifest has some; one flag for any other.
    pub(super) fn released_for(&mut self, key: &[u8]) -> Result<Option<Released>, CommandError> {
        if self.wait_intents || !self.h.routes.any_released() {
            return Ok(None);
        }
        let catalog = self.catalog()?;
        Released::of_key(&catalog, key)
    }

    /// Whether any of `keys` is a document, or an index entry, of a collection with released
    /// entries.
    pub(super) fn any_released<'k>(
        &mut self,
        keys: impl IntoIterator<Item = &'k [u8]>,
    ) -> Result<bool, CommandError> {
        if self.wait_intents || !self.h.routes.any_released() {
            return Ok(false);
        }
        for key in keys {
            if self.released_for(key)?.is_some() || self.released_index_key(key)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether the collection of number `number` has released entries: its counts kept by the ranges do not
    /// hold the documents only its files have.
    pub(super) fn released_number(&mut self, number: u32) -> bool {
        if self.wait_intents || !self.h.routes.any_released() {
            return false;
        }
        let Ok(catalog) = self.catalog() else { return true };
        let id = catalog.by_number(number).map_or(number, |(_, c)| c.id);
        catalog.archive_of(id).is_some_and(teseladb_meta::archive::ArchiveState::has_released)
    }

    /// The mark a command's read is at, `None` for the latest.
    fn plain_mark(&self) -> Option<Hlc> {
        self.read_mark.map(|m| m.at)
    }

    /// The released entries of the collection whose documents hold `key`, for a SQL fragment that reads its files
    /// beside its range (025 FR-064, T152-T154); `None` for a collection without them (one flag for any other).
    ///
    /// # Errors
    ///
    /// The collection's options do not read.
    pub(crate) fn sql_released(&mut self, key: &[u8]) -> Result<Option<Released>, CommandError> {
        self.released_for(key)
    }

    /// The mark a SQL fragment's read is at, which the released entries it takes are chosen by; `None` for the
    /// latest.
    pub(crate) fn sql_read_mark(&self) -> Option<Hlc> {
        self.plain_mark()
    }

    /// The local side of a SQL fragment's read of `[start, end)` of a collection with the released entries
    /// `released` (025 FR-064): at most `limit` local documents read, without those a file the read takes holds
    /// (the same documents, frozen when their window was), each as it is stored (`teseladb_keys::stored`); with how
    /// many were read and the key to go on from when the limit was met.
    ///
    /// # Errors
    ///
    /// As the backend's scan.
    pub(crate) fn sql_local_side(
        &mut self,
        released: &Released,
        (start, end, limit): (&[u8], &[u8], usize),
        concern: ReadConcern,
    ) -> Result<(Rows, usize, Option<Vec<u8>>), CommandError> {
        let read = self.plain_mark();
        let rows = self.scan_stored(start, end, limit.max(1), concern)?;
        let examined = rows.len();
        let next = match examined >= limit.max(1) {
            true => rows.last().map(|(k, _)| [k.as_slice(), &[0]].concat()),
            false => None,
        };
        let visible: Rows =
            rows.into_iter().filter(|(k, doc)| !released.hides(k, doc, read)).collect();
        Ok((visible, examined, next))
    }

    /// [`archive_reads::scan`] of a command's read, its stored values.
    pub(super) fn released_scan(
        &mut self,
        released: &Released,
        span: (&[u8], &[u8], usize),
        backward: bool,
        local: Local<'_>,
    ) -> Result<Rows, CommandError> {
        let read = match local {
            Local::Plain(_) => self.plain_mark(),
            Local::Txn(at, ..) => Some(at),
        };
        let mut sides = Sides { backend: self, local };
        archive_reads::scan(&mut sides, released, read, span, backward)
    }

    /// [`archive_reads::point`] of a transaction's read at `at`.
    pub(super) fn released_point(
        &mut self,
        released: &Released,
        key: &[u8],
        local: Local<'_>,
    ) -> Result<Option<Vec<u8>>, CommandError> {
        let read = match local {
            Local::Plain(_) => self.plain_mark(),
            Local::Txn(at, ..) => Some(at),
        };
        let mut sides = Sides { backend: self, local };
        archive_reads::point(&mut sides, released, read, key)
    }
}
