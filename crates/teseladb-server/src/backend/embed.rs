//! The requests of the embedding leader and of the search indexes with derived writes to the ranges' leaders (026
//! FR-065, `contracts/derived-writes.md`): the versions each range waits for an order for, the stored passages of a
//! version, and the orders themselves.

use teseladb_hlc::Hlc;
use teseladb_wire::error::{CommandError, INTERNAL_ERROR};

use super::ServerBackend;
use crate::data_wire::{RemoteReply, RemoteReq};
use crate::embed_driver::DerivedRow;

impl ServerBackend {
    /// The indexes with derived writes core 0 published last.
    pub fn embed_indexes(&self) -> std::sync::Arc<crate::embed_ranges::EmbedIndexes> {
        self.h.routes.embed_indexes()
    }

    /// The rings the providers' keys are sealed with, when the node has them.
    pub fn provider_rings(&self) -> Option<std::sync::Arc<crate::embed_providers::ProviderRings>> {
        self.h.routes.provider_keys()
    }

    /// What the leaders of the ranges of `[start, end)` hold of the derived writes of `index`, range by range in key
    /// order: up to `pending` versions waiting for their order in each range this node leads, and the stored
    /// passages of the versions of `read` (in key order), each asked of the range that holds its document.
    ///
    /// # Errors
    ///
    /// The ranges' errors, as for any request to their leaders, and an answer that does not read back.
    pub fn derived_rows(
        &mut self,
        (start, end): (&[u8], &[u8]),
        index: u64,
        pending: u32,
        read: &[(Vec<u8>, Hlc)],
    ) -> Result<Vec<DerivedRow>, CommandError> {
        let asker = self.h.node;
        let mut out = Vec::new();
        let mut at = start.to_vec();
        loop {
            let inside =
                |e_end: &[u8], k: &[u8]| k >= at.as_slice() && (e_end.is_empty() || k < e_end);
            let build = |e: &teseladb_router::table::RouteEntry, _| RemoteReq::Derived {
                index,
                asker,
                pending,
                read: read.iter().filter(|(k, _)| inside(&e.end, k)).cloned().collect(),
            };
            let (route, rows) = match self.data(&at, true, build)? {
                (route, RemoteReply::Rows(rows)) => (route, rows),
                _ => {
                    return Err(CommandError::new(
                        INTERNAL_ERROR,
                        "a range's derived writes came wrong",
                    ));
                }
            };
            for (key, value) in rows {
                let row = DerivedRow::decode(key, &value).ok_or_else(|| {
                    CommandError::new(INTERNAL_ERROR, "a range's derived writes do not read back")
                })?;
                out.push(row);
            }
            if route.end.is_empty() || route.end.as_slice() >= end {
                return Ok(out);
            }
            at = route.end;
        }
    }

    /// The bytes the derived writes of the documents of `[start, end)` take, every index included (026 FR-066), asked
    /// of the leaders of the ranges of the span in key order.
    ///
    /// # Errors
    ///
    /// The ranges' errors, as for any request to their leaders.
    pub fn derived_bytes_in(&mut self, (start, end): (&[u8], &[u8])) -> Result<u64, CommandError> {
        let mut total = 0u64;
        let mut at = start.to_vec();
        loop {
            let build = |e: &teseladb_router::table::RouteEntry, _| RemoteReq::DerivedBytes {
                start: at.clone(),
                end: if e.end.is_empty() || e.end.as_slice() >= end {
                    end.to_vec()
                } else {
                    e.end.clone()
                },
            };
            let route = match self.data(&at, true, build)? {
                (route, RemoteReply::Live { bytes }) => {
                    total = total.saturating_add(bytes);
                    route
                }
                _ => {
                    return Err(CommandError::new(
                        INTERNAL_ERROR,
                        "a range's derived bytes came wrong",
                    ));
                }
            };
            if route.end.is_empty() || route.end.as_slice() >= end {
                return Ok(total);
            }
            at = route.end;
        }
    }

    /// Proposes `body`, the order of a version of `document` (`teseladb_embed::derived::DerivedWrite`), on the leader
    /// of the range that holds the document; answered once applied.
    ///
    /// # Errors
    ///
    /// The range's errors, as for any request to its leader.
    pub fn derived_order(&mut self, document: &[u8], body: Vec<u8>) -> Result<Hlc, CommandError> {
        let cmd = teseladb_range::command::Command::DerivedWrite { body };
        self.archive_command(document, &cmd)
    }
}
