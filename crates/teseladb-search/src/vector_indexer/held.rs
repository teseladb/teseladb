//! The documents whose passages the tenant's `maxPassagesPerIndex` left out of a `vectorSearch` index (026 FR-071).
//!
//! The cap is the one the node applying a batch knows: a node that applies a batch before it hears that the cap was
//! raised or taken away leaves passages out that the other nodes index. Each such document stays marked in its
//! segment, also in the segment's file, and the first batch that finds room again (the cap raised or taken away, or
//! passages freed by deletions and new versions) embeds it again whole, after its own changes and with or without
//! them. Until then the index holds what the cap lets in.

use teseladb_bson::Document;

use super::VectorIndexer;

impl VectorIndexer {
    /// Documents with passages the tenant's cap left out, which wait for room (026 FR-071).
    pub fn held_documents(&self) -> u64 {
        self.segments.iter().map(|s| s.held).sum()
    }

    /// Whether the documents that wait are embedded again in a batch whose cap is `cap`: some wait and the index has
    /// room for more passages.
    pub(super) fn retries(&self, cap: Option<u64>) -> bool {
        self.held_documents() > 0 && cap.is_none_or(|c| self.passages_indexed() < c)
    }

    /// The documents that wait, as changes that apply their versions again, in key order.
    pub(super) fn held_versions(&self) -> Vec<(Vec<u8>, Option<Document>)> {
        let waiting = self.segments.iter().flat_map(|s| s.docs.iter().filter(|(_, d)| d.held));
        waiting.map(|(key, d)| (key.clone(), Some(d.doc.clone()))).collect()
    }
}
