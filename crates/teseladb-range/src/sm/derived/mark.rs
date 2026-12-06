//! The embedding mark of each index never moves back (026 FR-044, `contracts/derived-writes.md`):
//! the range keeps the highest closed mark its log published under local key `15`, the mark of an
//! index never passes it, and never goes below the mark the range published before. A version
//! whose order applied retires the derived writes of the versions it replaced once the mark and
//! the GC threshold passed it: no read asks for a mark between them any more (FR-066).

use std::cell::RefCell;
use std::collections::BTreeMap;

use teseladb_hlc::Hlc;
use teseladb_lsm::{EntryWrite, Kind, Lsm, LsmError};
use teseladb_multiraft::{ApplyCtx, ApplyError};
use teseladb_types::GroupId;

use super::{Derived, Track, Waiting, below, pending_key, scan_local};
use crate::sm::{RangeSm, decode_hlc, encode_hlc, local_key};

/// Local key of the highest closed mark the range published with an index of levels 2 and 3:
/// `00 · range · 15`, with the mark of 12 bytes.
const CLOSED_BOUND: u8 = 0x15;

/// The local key of range `range`'s closed bound.
#[must_use]
pub fn closed_bound_key(range: GroupId) -> Vec<u8> {
    local_key(range, CLOSED_BOUND)
}

/// Takes from `retiring` the versions at or below `limit`, with their retired bytes.
pub(super) fn take_passed(
    retiring: &mut BTreeMap<Waiting, u64>,
    limit: Hlc,
) -> Vec<(Waiting, u64)> {
    let passed: Vec<(Waiting, u64)> = retiring
        .iter()
        .take_while(|((v, _), _)| *v <= limit)
        .map(|(id, bytes)| (id.clone(), *bytes))
        .collect();
    retiring.retain(|(v, _), _| *v > limit);
    passed
}

impl Derived {
    /// Reads range `range`'s closed bound into `self`; `None` once `wait` says not to go on.
    pub(super) fn load_closed_bound(
        &mut self,
        lsm: &RefCell<Lsm>,
        range: GroupId,
        wait: &mut dyn FnMut(&RefCell<Lsm>) -> bool,
    ) -> Result<Option<()>, LsmError> {
        let key = closed_bound_key(range);
        let end = local_key(range, CLOSED_BOUND + 1);
        let Some(pairs) = scan_local(lsm, (key.clone(), end), wait)? else { return Ok(None) };
        self.closed_bound = pairs.iter().find(|(k, _)| *k == key).and_then(|(_, v)| decode_hlc(v));
        Ok(Some(()))
    }

    /// The mark of `index` with `pending` waiting and `last` as the range's last mark: just below
    /// the oldest version waiting, at most the closed bound, or the closed bound (`last` before
    /// the range has one) when none waits; never below the mark published before.
    pub(super) fn mark_of(
        &self,
        index: u64,
        pending: Option<&BTreeMap<Waiting, Track>>,
        last: Hlc,
    ) -> Hlc {
        let oldest = pending.and_then(|p| p.keys().next()).map(|(v, _)| below(*v));
        let computed = match (oldest, self.closed_bound) {
            (Some(o), Some(c)) => o.min(c),
            (Some(o), None) => o,
            (None, Some(c)) => c,
            (None, None) => last,
        };
        self.marks.get(&index).map_or(computed, |published| computed.max(*published))
    }
}

impl RangeSm {
    /// `SetClosedTs` of a range with an index of levels 2 and 3: keeps the closed mark as its
    /// bound, in memory and under local key `15`, so that a replica that restores the range's data
    /// or opens it again computes the same marks.
    pub(in crate::sm) fn note_closed_bound(
        &mut self,
        closed: Hlc,
        ctx: &ApplyCtx,
    ) -> Result<(), ApplyError> {
        let known = self.derived.catalog.is_some() && !self.embed_indexes().is_empty();
        if !known || self.derived.closed_bound.is_some_and(|b| b >= closed) {
            return Ok(());
        }
        let (key, value) = (closed_bound_key(self.range), encode_hlc(closed));
        self.write(ctx.index, ctx.ts, &[EntryWrite { key: &key, kind: Kind::Put, value: &value }])?;
        self.derived.closed_bound = Some(closed);
        Ok(())
    }

    /// The writes a split adds for the closed bound: the new range takes this range's.
    pub(super) fn split_closed_bound(&self, new_range: GroupId) -> Option<(Vec<u8>, Vec<u8>)> {
        self.derived.closed_bound.map(|b| (closed_bound_key(new_range), encode_hlc(b).to_vec()))
    }

    /// After `SetGcThreshold`: the versions whose order applied and that the mark and the new
    /// threshold passed retire the derived writes of the versions they replaced (026 FR-066).
    pub(in crate::sm) fn retire_below_gc(&mut self, ctx: &ApplyCtx) -> Result<(), ApplyError> {
        let indexes: Vec<u64> = self.derived.retiring.keys().copied().collect();
        for index in indexes {
            let limit = self.embed_mark(index).min(self.gc_threshold);
            let mut retiring = self.derived.retiring.get(&index).cloned().unwrap_or_default();
            let passed = take_passed(&mut retiring, limit);
            if passed.is_empty() {
                continue;
            }
            let keys: Vec<Vec<u8>> =
                passed.iter().map(|((v, d), _)| pending_key(self.range, index, *v, d)).collect();
            let bytes = passed.iter().map(|(_, b)| *b).sum();
            let live = self.live_after_derived(ctx, 0, bytes);
            let (live_key, live_value) = (crate::sm::live_key(self.range), live.to_be_bytes());
            let mut writes: Vec<EntryWrite<'_>> = keys
                .iter()
                .map(|k| EntryWrite { key: k, kind: Kind::Delete, value: &[] })
                .collect();
            writes.push(EntryWrite { key: &live_key, kind: Kind::Put, value: &live_value });
            self.write(ctx.index, ctx.ts, &writes)?;
            let retired: Vec<Waiting> = passed.into_iter().map(|(id, _)| id).collect();
            self.retire_before(index, &retired, ctx)?;
            self.live = live;
            self.derived.retiring.insert(index, retiring);
        }
        Ok(())
    }
}
