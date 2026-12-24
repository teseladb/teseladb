//! Scans served outside the range's core: the end of a key's range, a span's documents at a mark, the documents
//! a filter accepts with the blocks its zone maps rule out skipped, the pieces of a span, and a count.

use super::*;

impl ServerBackend {
    /// Where the range that holds `key` ends (empty: at the end of the keys), as this worker's
    /// routing table has it; `None` when no range holds it.
    pub(in crate::backend) fn range_end_of(&mut self, key: &[u8]) -> Option<Vec<u8>> {
        self.h.routes.span_of(&mut self.outside.routes, key).map(|(_, _, end)| end.to_vec())
    }

    /// The documents of `[start, end)` that one range holds, at most `limit`, read on this thread
    /// when its view serves them (005 FR-028, H-011, H-009 and H-003 of the native tests): from
    /// `start` up, or from `end` down when `backward`; with where that range's part of the span
    /// ends (or starts, backward). `None` when the read goes to the core. The
    /// blocks it lacks it reads from their files, at most [`MAX_SCAN_BLOCKS`].
    pub(in crate::backend) fn scan_outside(
        &mut self,
        span: (&[u8], &[u8]),
        part: (usize, bool),
        concern: ReadConcern,
    ) -> Option<(Vec<u8>, Rows)> {
        self.scan_outside_at(span, part, concern, None)
    }

    /// As [`ServerBackend::scan_outside`], at the fixed mark `at` when one is given (a SQL
    /// statement's, 025 FR-023): the range's view serves it when it applied every entry up to
    /// `at` ([`RangeView::scan_at_pausing`]); it does not wait for the view to hold the writes
    /// answered before the read began, since every write at or below `at` is in a view that
    /// applied `at`.
    pub(in crate::backend) fn scan_outside_at(
        &mut self,
        (start, end): (&[u8], &[u8]),
        (limit, backward): (usize, bool),
        concern: ReadConcern,
        at: Option<Hlc>,
    ) -> Option<(Vec<u8>, Rows)> {
        // Forward, the part of the range of `start`; backward, of the range of the keys just
        // below `end` (H-003). The boundary returned is where the next part starts or ends.
        let (g, core, (lo, hi)) = match backward {
            false => {
                let (g, core, range_end) =
                    unrouted(self.h.routes.span_of(&mut self.outside.routes, start))?;
                let hi = match range_end.is_empty() || end <= range_end {
                    true => end.to_vec(),
                    false => range_end.to_vec(),
                };
                (g, core, (start.to_vec(), hi))
            }
            true => {
                let (g, core, range_start) =
                    unrouted(self.h.routes.span_below(&mut self.outside.routes, end))?;
                (g, core, (range_start.max(start).to_vec(), end.to_vec()))
            }
        };
        let core = usize::from(core);
        let (view, begun) = self.view_at(core, g, at)?;
        let at = at.map(|mark| self.at_of(mark));
        if self.outside.caches.len() <= core {
            self.outside.caches.resize_with(core + 1, ViewCache::default);
        }
        let origin = self.h.origin;
        let asked = std::cell::Cell::new(None);
        let now = || {
            let at = Instant::now();
            asked.set(Some(at));
            let since = at.saturating_duration_since(origin);
            Nanos(u64::try_from(since.as_nanos()).unwrap_or(u64::MAX))
        };
        let dir = self.h.data_dir.clone();
        let Outside { caches, files, .. } = &mut self.outside;
        let supply = |need: &BlockNeed| {
            let Some(dir) = dir.as_deref() else { return false };
            wait::yield_if_asked();
            block(files, dir, need).is_some_and(|b| view.lsm().supply(need, &b).is_ok())
        };
        let span = (lo.as_slice(), hi.as_slice());
        let part = (Part { docs: limit, backward, blocks: MAX_SCAN_BLOCKS }, &begun);
        // The shard's other work runs between two batches once the task quota is used up: a
        // long part held the reactor 25-33 ms (stall reports of the one-node load p23).
        let pause = wait::yield_if_asked;
        let cache = &mut caches[core];
        let read = match at {
            None => view.scan_begun_pausing(cache, span, part, now, concern, supply, pause),
            Some(at) => view.scan_at_pausing(cache, span, part.0, at, now, concern, supply, pause),
        };
        let Some(read) = read else {
            DECLINED.fetch_add(1, Ordering::Relaxed);
            return None;
        };
        self.tally(core, g, asked.get().unwrap_or_else(Instant::now));
        // A part that stopped at its blocks goes on from there (005 FR-033); any other ends at
        // the range's end, or at its number of documents.
        let boundary = read.next.unwrap_or(if backward { lo } else { hi });
        Some((boundary, read.rows.into_iter().map(|(k, (_, v))| (k, v)).collect()))
    }

    /// The bounds, type by type, of top-level field `field` among the documents of `[start, end)`
    /// of collection number `collection` at `at`, a SQL statement's mark, from the column blocks of
    /// the view of the range of `start` this node leads (025, `min` and `max` from the blocks,
    /// [`teseladb_range::view::RangeView::bounds_at`]); the blocks the cache lacks are read from
    /// their files on this thread. `None` when the view cannot give them (the caller reads the
    /// span) and for a collection with windows released to the cold tier.
    pub(crate) fn range_bounds_at(
        &mut self,
        collection: u32,
        (start, end): (&[u8], &[u8]),
        field: &str,
        at: Hlc,
    ) -> Option<teseladb_keys::columns::Bounds> {
        if self.released_number(collection) {
            return None;
        }
        let entry = self.h.routes.lookup(start)?;
        let core = usize::from(entry.core);
        let view = unviewed(self.h.views.get(core).and_then(|v| v.get(entry.group)))?;
        if self.outside.caches.len() <= core {
            self.outside.caches.resize_with(core + 1, ViewCache::default);
        }
        let origin = self.h.origin;
        let now = || {
            let since = Instant::now().saturating_duration_since(origin);
            Nanos(u64::try_from(since.as_nanos()).unwrap_or(u64::MAX))
        };
        let dir = self.h.data_dir.clone();
        let Outside { caches, files, .. } = &mut self.outside;
        let supply = |need: &BlockNeed| {
            let Some(dir) = dir.as_deref() else { return false };
            wait::yield_if_asked();
            block(files, dir, need).is_some_and(|b| view.lsm().supply(need, &b).is_ok())
        };
        view.bounds_at(&mut caches[core], (start, end), field, at, now, supply)
    }

    /// The documents of `[start, end)` of collection number `collection` at `at` that a SQL statement sees locally
    /// beside the files of the cold tier, and with `field` the bounds of its values among them, from the column
    /// blocks of the view of the range of `start` this node leads (025 T240,
    /// [`teseladb_range::view::RangeView::visible_at`]): without those whose rule field `rule` is a date of a
    /// window of `hidden`. `Err` with why when the view cannot give them (the caller reads the span); `None` in it:
    /// this node leads no view of the range.
    pub(crate) fn range_visible_at(
        &mut self,
        (start, end): (&[u8], &[u8]),
        (rule, hidden): (&str, &[teseladb_range::view::HiddenWindow]),
        field: Option<&str>,
        at: Hlc,
    ) -> Result<teseladb_range::view::Visible, Option<teseladb_range::view::Unseen>> {
        let entry = self.h.routes.lookup(start).ok_or(None)?;
        let core = usize::from(entry.core);
        let views = self.h.views.get(core);
        // As a scan at a fixed mark: the views of the core are asked to close above what they applied.
        if let Some(v) = views {
            v.ask_closed();
        }
        let view = unviewed(views.and_then(|v| v.get(entry.group))).ok_or(None)?;
        if self.outside.caches.len() <= core {
            self.outside.caches.resize_with(core + 1, ViewCache::default);
        }
        let origin = self.h.origin;
        let now = || {
            let since = Instant::now().saturating_duration_since(origin);
            Nanos(u64::try_from(since.as_nanos()).unwrap_or(u64::MAX))
        };
        let dir = self.h.data_dir.clone();
        let Outside { caches, files, .. } = &mut self.outside;
        let supply = |need: &BlockNeed| {
            let Some(dir) = dir.as_deref() else { return false };
            wait::yield_if_asked();
            block(files, dir, need).is_some_and(|b| view.lsm().supply(need, &b).is_ok())
        };
        view.visible_at_why(&mut caches[core], (start, end), (rule, hidden), field, at, now, supply)
            .map_err(Some)
    }

    /// As [`ServerBackend::scan_outside`] in key order, over at most `examine` documents of the
    /// part of the span in the range of `start`, of which only those `keep` accepts are copied
    /// (010 FR-027), passing over the blocks `prune` rules out (004 FR-039); with where the scan
    /// goes on. At the fixed mark `at` when one is given (a SQL fragment's, 025 FR-023, FR-052):
    /// the view serves it as [`ServerBackend::scan_outside_at`] says, and `prune` passes over the
    /// blocks the fragment's dynamic filters rule out. `None` when the read goes to the core.
    pub(in crate::backend) fn scan_matching_outside(
        &mut self,
        (start, end): (&[u8], &[u8]),
        examine: usize,
        (concern, at): (ReadConcern, Option<Hlc>),
        (keep, prune): (&mut teseladb_wire::commands::Keep<'_>, Prune<'_>),
    ) -> Option<teseladb_wire::commands::Matching> {
        let (g, core, range_end) =
            unrouted(self.h.routes.span_of(&mut self.outside.routes, start))?;
        let hi = match range_end.is_empty() || end <= range_end {
            true => end.to_vec(),
            false => range_end.to_vec(),
        };
        let core = usize::from(core);
        let (view, begun) = self.view_at(core, g, at)?;
        let at = at.map(|mark| self.at_of(mark));
        if self.outside.caches.len() <= core {
            self.outside.caches.resize_with(core + 1, ViewCache::default);
        }
        let origin = self.h.origin;
        let asked = std::cell::Cell::new(None);
        let now = || {
            let at = Instant::now();
            asked.set(Some(at));
            let since = at.saturating_duration_since(origin);
            Nanos(u64::try_from(since.as_nanos()).unwrap_or(u64::MAX))
        };
        let dir = self.h.data_dir.clone();
        let Outside { caches, files, pace, .. } = &mut self.outside;
        let supply = |need: &BlockNeed| {
            let Some(dir) = dir.as_deref() else { return false };
            wait::yield_if_asked();
            block(files, dir, need).is_some_and(|b| view.lsm().supply(need, &b).is_ok())
        };
        // The shard's other work runs between two batches once the task quota is used up: the
        // core's turns and the device log's writer do not wait for the whole part.
        let keep = |batch: &[&[u8]]| pace.run(batch, keep);
        let span = (start, hi.as_slice());
        let most = (examine, MAX_SCAN_BLOCKS, &begun);
        let cache = &mut caches[core];
        let read = match at {
            None => {
                view.scan_matching_begun(cache, span, most, now, concern, supply, (keep, prune))
            }
            Some(at) => {
                let most = (examine, MAX_SCAN_BLOCKS);
                view.scan_matching_at(cache, span, most, at, now, concern, supply, (keep, prune))
            }
        };
        let Some(m) = read else {
            DECLINED.fetch_add(1, Ordering::Relaxed);
            return None;
        };
        self.tally(core, g, asked.get().unwrap_or_else(Instant::now));
        // It stopped at its number of documents, or at the end of this range's part: the span
        // goes on in the next range unless that was its end.
        let next = m.next.or_else(|| (hi.as_slice() < end).then_some(hi));
        Some(teseladb_wire::commands::Matching {
            rows: m.rows.into_iter().map(|(k, (_, v))| (k, v)).collect(),
            seen: m.seen,
            examined: m.examined,
            next,
        })
    }

    /// As [`ServerBackend::scan_matching_outside`] for an aggregation's part that takes the
    /// columns `want` (010 FR-033): the data blocks the storage gives as their column blocks come
    /// whole, the other documents only when `keep` accepts them, all in key order, with the
    /// documents examined and where the scan goes on. At the fixed mark `at` when one is given (a
    /// SQL fragment's, 025 FR-023, FR-052), as [`ServerBackend::scan_matching_outside`] reads at
    /// it. `None` when the read goes to the core.
    pub(in crate::backend) fn scan_pieces_outside(
        &mut self,
        (start, end): (&[u8], &[u8]),
        examine: usize,
        (concern, at): (ReadConcern, Option<Hlc>),
        (keep, prune): (&mut teseladb_wire::commands::Keep<'_>, Prune<'_>),
        want: Arc<[String]>,
    ) -> Option<teseladb_range::view::Pieces> {
        let (g, core, range_end) =
            unrouted(self.h.routes.span_of(&mut self.outside.routes, start))?;
        let hi = match range_end.is_empty() || end <= range_end {
            true => end.to_vec(),
            false => range_end.to_vec(),
        };
        let core = usize::from(core);
        let (view, begun) = self.view_at(core, g, at)?;
        let at = at.map(|mark| self.at_of(mark));
        if self.outside.caches.len() <= core {
            self.outside.caches.resize_with(core + 1, ViewCache::default);
        }
        let origin = self.h.origin;
        let asked = std::cell::Cell::new(None);
        let now = || {
            let at = Instant::now();
            asked.set(Some(at));
            let since = at.saturating_duration_since(origin);
            Nanos(u64::try_from(since.as_nanos()).unwrap_or(u64::MAX))
        };
        let dir = self.h.data_dir.clone();
        let Outside { caches, files, pace, .. } = &mut self.outside;
        let supply = |need: &BlockNeed| {
            let Some(dir) = dir.as_deref() else { return false };
            wait::yield_if_asked();
            block(files, dir, need).is_some_and(|b| view.lsm().supply(need, &b).is_ok())
        };
        let keep = |batch: &[&[u8]]| pace.run(batch, keep);
        let span = (start, hi.as_slice());
        let cache = &mut caches[core];
        let read = match at {
            None => {
                let most = (examine, MAX_SCAN_BLOCKS, &begun);
                view.scan_pieces_begun(cache, span, most, now, concern, supply, (keep, prune), want)
            }
            // A SQL fragment's part at its statement's mark (025 FR-023, FR-052).
            Some(at) => {
                let most = (examine, MAX_SCAN_BLOCKS);
                view.scan_pieces_at(
                    cache,
                    span,
                    most,
                    at,
                    now,
                    concern,
                    supply,
                    (keep, prune),
                    want,
                )
            }
        };
        let Some(mut read) = read else {
            DECLINED.fetch_add(1, Ordering::Relaxed);
            return None;
        };
        self.tally(core, g, asked.get().unwrap_or_else(Instant::now));
        // It stopped at its number of documents, or at the end of this range's part: the span
        // goes on in the next range unless that was its end.
        read.next = read.next.or_else(|| (hi.as_slice() < end).then_some(hi));
        Some(read)
    }

    /// The live documents of collection `coll` in `[start, end)`, its documents' keys, added up
    /// from the counts each range's view carries, on this thread (H-004 of the native tests,
    /// 005 FR-028); `None` when a range has no view, its counts are estimated or a write holds
    /// a latch, and the count goes to the cores.
    pub(in crate::backend) fn count_outside(
        &mut self,
        coll: (u32, u32),
        (start, end): (&[u8], &[u8]),
    ) -> Option<u64> {
        let origin = self.h.origin;
        // The monotonic time each view asks for once its mark is taken, which its tally counts
        // too; one wall clock reading for all the marks, as the HLC never goes below its own.
        let asked = std::cell::Cell::new(None);
        let now = || {
            let at = Instant::now();
            asked.set(Some(at));
            Nanos(
                u64::try_from(at.saturating_duration_since(origin).as_nanos()).unwrap_or(u64::MAX),
            )
        };
        let wall = crate::clock::wall_ms();
        let mut total = 0u64;
        let mut from = start.to_vec();
        loop {
            let (g, core, _) = self.h.routes.span_of(&mut self.outside.routes, &from)?;
            let Some(view) = self.h.views.get(usize::from(core)).and_then(|v| v.get(g)) else {
                DECLINED.fetch_add(1, Ordering::Relaxed);
                return None;
            };
            // The view says where its range ends, as applied: the routes may be older than a
            // split, and a range's counts say nothing of the keys it no longer holds.
            let Some((n, range_end)) = view.count(coll, &from, (wall, &now), ReadConcern::Local)
            else {
                DECLINED.fetch_add(1, Ordering::Relaxed);
                return None;
            };
            total = total.saturating_add(n);
            let range_end = range_end.to_vec();
            self.tally(usize::from(core), g, asked.get().unwrap_or_else(Instant::now));
            if range_end.is_empty() || range_end.as_slice() >= end {
                return Some(total);
            }
            from = range_end;
        }
    }
}

/// Whether a data block may hold a document a scan's filter accepts, from its zone map (004
/// FR-039).
type Prune<'a> = &'a dyn Fn(&dyn teseladb_keys::zone::Zones) -> bool;
