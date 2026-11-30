//! What the archive job asks of the ranges (025 FR-065, contracts/archive.md): a range's archive
//! state from its leader, the archive's range commands proposed by it, and the read of a window's
//! documents at a fixed mark that never pushes an intent.

use teseladb_range::archive::Archive;
use teseladb_range::command::Command;
use teseladb_range::read::ReadConcern;
use teseladb_router::table::RouteEntry;
use teseladb_wire::commands::Backend;
use teseladb_wire::error::{CommandError, INTERNAL_ERROR, WRITE_CONFLICT};

use super::ServerBackend;
use crate::data_wire::{RemoteReply, RemoteReq};
use teseladb_hlc::Hlc;

/// The message of a read of the archive job that met an intent ([`intent_pending`]).
pub const INTENT_PENDING: &str = "an intent of the archived window is pending";

/// The error of a read of the archive job that met an intent: the job waits for its transaction
/// and reads again at a later mark, never pushing it (pushing would raise its commit above the
/// read's mark, and `Release` would then hide a document missing from the file).
pub fn intent_pending() -> CommandError {
    CommandError::new(WRITE_CONFLICT, INTENT_PENDING)
}

/// Whether `e` is [`intent_pending`].
pub fn is_intent_pending(e: &CommandError) -> bool {
    e.code == WRITE_CONFLICT && e.errmsg == INTENT_PENDING
}

/// A range's archive state as its leader holds it.
#[derive(Clone, Debug)]
pub struct RangeArchive {
    /// The range's route.
    pub route: RouteEntry,
    /// Its archive state.
    pub archive: Archive,
    /// Its first key.
    pub start: Vec<u8>,
    /// Its end (empty: none).
    pub end: Vec<u8>,
    /// The mark of the last entry it applied that wrote anything.
    pub applied: Hlc,
    /// Its GC threshold.
    pub gc: Hlc,
}

impl ServerBackend {
    /// The backend whose reads fail with [`intent_pending`] when they meet an intent, instead of
    /// pushing its transaction: the archive job's.
    pub fn waiting_intents(self) -> ServerBackend {
        let mut b = self;
        b.wait_intents = true;
        b
    }

    /// The node's clock now.
    pub fn clock_mark(&self) -> Hlc {
        self.h.clock.0.peek()
    }

    /// The manifests whose objects wait to be deleted (025 FR-068, T158): of dropped
    /// collections, and of collections whose rule was taken away with `purge`, by collection.
    ///
    /// # Errors
    ///
    /// The catalog does not read.
    pub fn archive_dropped(
        &mut self,
    ) -> Result<Vec<(u32, teseladb_meta::archive::ArchiveState)>, CommandError> {
        let catalog = self.catalog()?;
        Ok(catalog.archive_dropped.iter().map(|(id, s)| (*id, s.clone())).collect())
    }

    /// The cluster's archive keys, wrapped, of this node's copy of Group 0 (025 FR-066).
    ///
    /// # Errors
    ///
    /// Group 0 does not answer in time, or its answer does not read.
    pub fn archive_keys(
        &mut self,
    ) -> Result<teseladb_meta::archive_keys::ArchiveKeys, CommandError> {
        use crate::catalog_ops::{CatalogAnswer, CatalogReq};
        use crate::logic::NodeMsg;
        let until = self.until();
        loop {
            let asked = self.ask(0, |tx| NodeMsg::Catalog(CatalogReq::ArchiveKeys, tx), until);
            if let Some(CatalogAnswer::Dump(bytes)) = asked {
                return teseladb_meta::archive_keys::ArchiveKeys::from_bytes(&bytes).map_err(|e| {
                    CommandError::new(INTERNAL_ERROR, format!("the archive keys: {e:?}"))
                });
            }
            if std::time::Instant::now() >= until {
                return Err(super::catalog_gave_up(self.max_until, false));
            }
            teseladb_io::engine::wait::sleep(super::RETRY_PAUSE);
        }
    }

    /// Records `cmd`, a `Group0Command::ArchiveKey` of this node, through Group 0's leader.
    ///
    /// # Errors
    ///
    /// Group 0 does not answer in time; its refusal is the inner error.
    pub fn archive_key_change(
        &mut self,
        cmd: teseladb_meta::command::Group0Command,
    ) -> Result<Result<(), teseladb_meta::group0::Group0Error>, CommandError> {
        let r = self.group0_change(crate::catalog_ops::CatalogReq::ArchiveKey(cmd))?;
        Ok(r.map(drop))
    }

    /// The archive state of the range that holds `key`, from its leader.
    ///
    /// # Errors
    ///
    /// The range's errors, as for any request to its leader.
    pub fn range_archive(&mut self, key: &[u8]) -> Result<RangeArchive, CommandError> {
        match self.data(key, true, |_, _| RemoteReq::ArchiveState)? {
            (route, RemoteReply::ArchiveState { archive, start, end, applied, gc }) => {
                let archive = Archive::decode(&archive).map_err(|e| {
                    CommandError::new(INTERNAL_ERROR, format!("a range's archive state: {e}"))
                })?;
                // A read at the node's clock from now on is above every command of the state.
                self.h.clock.0.update(applied);
                Ok(RangeArchive { route, archive, start, end, applied, gc })
            }
            _ => Err(CommandError::new(INTERNAL_ERROR, "a range's archive state came wrong")),
        }
    }

    /// The GC threshold of the range that holds `key`, from its leader, asked until `until` at the latest (the
    /// command's deadline; `None`: the backend's own): what an open SQL cursor's mark is compared with (025 FR-023).
    ///
    /// # Errors
    ///
    /// The range's errors, as for any request to its leader.
    pub fn range_gc_threshold(
        &mut self,
        key: &[u8],
        until: Option<std::time::Instant>,
    ) -> Result<Hlc, CommandError> {
        let kept = std::mem::replace(&mut self.max_until, until);
        let gc = self.range_archive(key).map(|range| range.gc);
        self.max_until = kept;
        gc
    }

    /// Proposes `cmd` on the leader of the range that holds `key`: the mark of its entry once
    /// applied. A `Freeze` waits there for the writes of its span ([`RangeHost::archive`]).
    ///
    /// [`RangeHost::archive`]: teseladb_range::host::RangeHost::archive
    ///
    /// # Errors
    ///
    /// The range's errors, as for any request to its leader.
    pub fn archive_command(&mut self, key: &[u8], cmd: &Command) -> Result<Hlc, CommandError> {
        let encoded = cmd.encode();
        match self.data(key, true, |_, _| RemoteReq::Archive { cmd: encoded.clone() })? {
            (_, RemoteReply::Fenced { ts }) => Ok(ts),
            _ => Err(CommandError::new(INTERNAL_ERROR, "an archive command answered wrong")),
        }
    }

    /// The documents of `[start, end)` at mark `at`, at most `limit`, in key order, with their
    /// keys. A read that meets an intent fails with [`intent_pending`] when the backend is
    /// [`ServerBackend::waiting_intents`].
    ///
    /// # Errors
    ///
    /// The ranges' errors.
    pub fn scan_at_mark(
        &mut self,
        (start, end): (&[u8], &[u8]),
        at: Hlc,
        limit: usize,
    ) -> Result<Vec<(Vec<u8>, Vec<u8>)>, CommandError> {
        let before = self.read_mark;
        self.read_mark =
            Some(teseladb_txn::causal::ReadMark { at, learned: false, uncertain_to: None });
        let rows = self.scan(start, end, limit, ReadConcern::Majority);
        self.read_mark = before;
        rows
    }
}
