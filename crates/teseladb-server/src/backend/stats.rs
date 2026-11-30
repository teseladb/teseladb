//! The count of a range at a SQL statement's mark from the counts its leader keeps (025, the original's
//! `AggregateStatistics`; 007 FR-039): what a leaf fragment that only counts its rows sends in place of reading them,
//! when the range's view holds that count exactly ([`teseladb_range::view::RangeView::count_at`]).
//!
//! The counts leave out the intents of a transaction until their resolution, as `count` without a filter does
//! (007 FR-039): the coordinator, and then the node of the range, rule out the transactions of their own node that
//! answered their commit and whose intents in the span are not resolved yet, and a collection with windows released
//! to the cold tier, whose released documents a read hides and the counts keep.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use teseladb_hlc::Hlc;
use teseladb_types::Nanos;

use super::ServerBackend;

/// Ranges whose count a fragment sent from their statistics instead of reading them.
static COUNTED_AT_MARK: AtomicU64 = AtomicU64::new(0);

/// The ranges whose count the fragments of this node's statements sent from the range's statistics at the statement's
/// mark, since the node started.
pub fn ranges_counted_at_mark() -> u64 {
    COUNTED_AT_MARK.load(Ordering::Relaxed)
}

/// Pieces whose `min` and `max` a fragment sent from the bounds of their column blocks instead of reading them.
static BOUNDED_AT_MARK: AtomicU64 = AtomicU64::new(0);

/// The pieces whose `min` and `max` the fragments of this node's statements sent from the bounds of their column
/// blocks at the statement's mark, since the node started.
pub fn pieces_bounded_at_mark() -> u64 {
    BOUNDED_AT_MARK.load(Ordering::Relaxed)
}

/// Counts a piece whose `min` and `max` a fragment sent from the bounds of its blocks.
pub(crate) fn note_bounded_at_mark() {
    BOUNDED_AT_MARK.fetch_add(1, Ordering::Relaxed);
}

impl ServerBackend {
    /// Whether the counts of the ranges of `span`, the keys of collection number `collection`, may stand for its
    /// documents: no window of the collection is released to the cold tier, and no transaction of this node that
    /// answered its commit has intents not resolved yet in a range of the span.
    pub(crate) fn counts_stand_for_documents(
        &mut self,
        collection: u32,
        span: (&[u8], &[u8]),
    ) -> bool {
        !self.released_number(collection) && !self.unresolved_over(span.0, span.1)
    }

    /// Whether collection `collection` has windows released to the cold tier, whose files the SQL fragments of its
    /// ranges read beside them (025 FR-064, T152-T154).
    pub(crate) fn has_released(&mut self, collection: u32) -> bool {
        self.released_number(collection)
    }

    /// Whether the row groups of the released files of collection `collection` may stand for their rows in a
    /// statement over `span` (025 T240): the collection has released windows and no transaction of this node that
    /// answered its commit has intents not resolved yet in a range of the span (whose writes the local side then
    /// reads, and which may be over a released key).
    pub(crate) fn archive_statistics_stand(
        &mut self,
        collection: u32,
        span: (&[u8], &[u8]),
    ) -> bool {
        self.released_number(collection) && !self.unresolved_over(span.0, span.1)
    }

    /// The live documents of collection `coll` (tenant and number) in `span` at `at`, from the view of the range of
    /// `span` this node leads, when it holds them exactly ([`ServerBackend::counts_stand_for_documents`] and
    /// [`teseladb_range::view::RangeView::count_at`]); `docs` is the span of the collection's document keys. `None`:
    /// the fragment reads the span.
    #[expect(
        clippy::type_complexity,
        reason = "the fragment's span and the collection's document span, read together"
    )]
    pub(crate) fn range_count_at(
        &mut self,
        coll: (u32, u32),
        (span, docs): ((&[u8], &[u8]), (&[u8], &[u8])),
        at: Hlc,
    ) -> Option<u64> {
        if !self.counts_stand_for_documents(coll.1, span) {
            return None;
        }
        let entry = self.h.routes.lookup(span.0)?;
        let view = self.h.views.get(usize::from(entry.core))?.get(entry.group)?;
        let origin = self.h.origin;
        let now = || {
            let since = Instant::now().saturating_duration_since(origin);
            Nanos(u64::try_from(since.as_nanos()).unwrap_or(u64::MAX))
        };
        view.count_at(coll, (span, docs), at, now)
    }
}

/// Counts a range whose count a fragment sent from its statistics.
pub(crate) fn note_counted_at_mark() {
    COUNTED_AT_MARK.fetch_add(1, Ordering::Relaxed);
}
