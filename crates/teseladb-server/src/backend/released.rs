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
use teseladb_wire::archive_reads::{self, ArchiveSides, FileRows, Released, ReleasedFile, Rows};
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
            Some(files) => files.rows(&file.object),
            None => Err(archive_reads::unreachable_store(
                &file.object,
                "this node has no --archive-url",
            )),
        }
    }
}

impl ServerBackend {
    /// The released entries of the collection of `key`, when its manifest has some; one flag for any other.
    pub(super) fn released_for(&mut self, key: &[u8]) -> Result<Option<Released>, CommandError> {
        if self.wait_intents || !self.h.routes.any_released() {
            return Ok(None);
        }
        let catalog = self.catalog()?;
        Released::of_key(&catalog, key)
    }

    /// Whether any of `keys` is a document of a collection with released entries.
    pub(super) fn any_released<'k>(
        &mut self,
        keys: impl IntoIterator<Item = &'k [u8]>,
    ) -> Result<bool, CommandError> {
        if self.wait_intents || !self.h.routes.any_released() {
            return Ok(false);
        }
        for key in keys {
            if self.released_for(key)?.is_some() {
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
