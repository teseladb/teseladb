//! The build of a search index of levels 2 and 3 over the documents a range already held (026
//! `contracts/derived-writes.md`, 005 `range-commands.md`, kind 32): `EmbedBackfill` leaves the
//! versions the leader read waiting for their order, and its last order notes the definition built
//! under local key `14 · index`. A split copies the key to both halves; a merge keeps it only if
//! both ranges had the same version of the definition.
//!
//! A version that may have derived writes of an earlier definition (the range built one, or
//! applied derived writes of an index past its first definition) waits with [`STALE`] as its
//! retired bytes: the leader then reads the bytes of the version's own derived writes, which its
//! first order carries, and that order hides them before it writes its own.

use std::cell::RefCell;

use teseladb_embed::derived::FIRST_DEFINITION;
use teseladb_hlc::Hlc;
use teseladb_keys::KeyBuilder;
use teseladb_lsm::{EntryWrite, Kind, Lsm, LsmError};
use teseladb_multiraft::{ApplyCtx, ApplyError};
use teseladb_types::GroupId;

use super::{Derived, RETIRING, Track, below, pending_key, scan_local};
use crate::sm::{RangeOutput, RangeSm, local_key};

/// Local keys of the indexes built over the range's documents: `00 · range · 14 · index`, with
/// the version of the definition built (u64, big-endian).
const BACKFILLED: u8 = 0x14;

/// The retired bytes of a version waiting for its order of a new definition while the derived
/// writes of the earlier one are still stored under it.
pub(super) const STALE: u64 = u64::MAX;

/// The local key that notes `index` as built in range `range`.
pub(super) fn backfilled_key(range: GroupId, index: u64) -> Vec<u8> {
    let mut k = local_key(range, BACKFILLED);
    k.extend_from_slice(&index.to_be_bytes());
    k
}

/// The local keys of the indexes built in range `range`.
fn backfilled_interval(range: GroupId) -> (Vec<u8>, Vec<u8>) {
    (local_key(range, BACKFILLED), local_key(range, BACKFILLED + 1))
}

/// The index and definition a local key `14` and its value hold.
fn backfilled_of(key: &[u8], value: &[u8]) -> Option<(u64, u64)> {
    let index = u64::from_be_bytes(key.get(10..18)?.try_into().ok()?);
    Some((index, u64::from_be_bytes(value.try_into().ok()?)))
}

impl Derived {
    /// Reads the indexes built in range `range` into `self`; `None` once `wait` says not to go on.
    pub(super) fn load_backfilled(
        &mut self,
        lsm: &RefCell<Lsm>,
        range: GroupId,
        wait: &mut dyn FnMut(&RefCell<Lsm>) -> bool,
    ) -> Result<Option<()>, LsmError> {
        let Some(pairs) = scan_local(lsm, backfilled_interval(range), wait)? else {
            return Ok(None);
        };
        self.backfilled = pairs.iter().filter_map(|(k, v)| backfilled_of(k, v)).collect();
        Ok(Some(()))
    }
}

impl RangeSm {
    /// The version of the definition of `index` built over the range's documents, if any.
    #[must_use]
    pub fn embed_backfilled(&self, index: u64) -> Option<u64> {
        self.derived.backfilled.get(&index).copied()
    }

    /// The build the range waits for: `Some` with the version built until now (`None` for none)
    /// when its catalog holds `index` with another definition (026 `derived-writes.md`).
    #[must_use]
    pub fn embed_unbuilt(&self, index: u64) -> Option<Option<u64>> {
        let shape = self.derived.catalog.as_ref()?.shape(index)?;
        let built = self.embed_backfilled(index);
        (built != Some(shape.definition)).then_some(built)
    }

    /// Whether the range may hold derived writes of `index` of a definition before `definition`
    /// under its versions: it built an earlier one, or it applied derived writes (it has a mark)
    /// of an index that is no longer at its first definition, whose writes before the change no
    /// build noted.
    fn may_hold_earlier(&self, index: u64, definition: u64) -> bool {
        self.embed_backfilled(index).is_some()
            || (definition != FIRST_DEFINITION && self.derived.marks.contains_key(&index))
    }

    /// Whether the range waits for an order of `version` of `document` of a new definition while
    /// the derived writes of the earlier one are still stored under it.
    pub(super) fn stale(&self, index: u64, document: &[u8], version: Hlc) -> bool {
        let id = (version, document.to_vec());
        let track = self.derived.pending.get(&index).and_then(|p| p.get(&id));
        track.is_some_and(|t| t.next == 0 && t.retired == STALE)
    }

    /// `EmbedBackfill`: leaves the versions of `documents` waiting for their order with next
    /// ordinal 0, but those already waiting or retiring, and with the last order notes the build.
    /// An order of an index the catalog does not hold, of another definition, or of a build
    /// already noted is discarded.
    pub(in crate::sm) fn apply_backfill(
        &mut self,
        index: u64,
        definition: u64,
        documents: &[(Vec<u8>, Hlc)],
        last: bool,
        ctx: &ApplyCtx,
    ) -> Result<RangeOutput, ApplyError> {
        let shape = self.derived.catalog.as_ref().and_then(|c| c.shape(index));
        let current = shape.is_some_and(|s| s.definition == definition);
        if !current || self.embed_backfilled(index) == Some(definition) {
            return Ok(RangeOutput::DerivedDiscarded);
        }
        let retired = match self.may_hold_earlier(index, definition) {
            true => STALE,
            false => 0,
        };
        let track = Track { next: 0, retired };
        let tracked = |d: &Derived, id: &(Hlc, Vec<u8>)| {
            d.pending.get(&index).is_some_and(|p| p.contains_key(id))
        };
        let added: Vec<(Hlc, Vec<u8>)> = documents
            .iter()
            // A document past the range's bounds belongs to the range a split gave it.
            .filter(|(document, _)| {
                *document >= self.start && (self.end.is_empty() || *document < self.end)
            })
            .map(|(document, version)| (*version, document.clone()))
            .filter(|id| !tracked(&self.derived, id))
            .collect();
        let keys: Vec<Vec<u8>> =
            added.iter().map(|(v, d)| pending_key(self.range, index, *v, d)).collect();
        let value = track.value();
        let mut writes: Vec<EntryWrite<'_>> =
            keys.iter().map(|k| EntryWrite { key: k, kind: Kind::Put, value: &value }).collect();
        let (built_key, built) = (backfilled_key(self.range, index), definition.to_be_bytes());
        if last {
            writes.push(EntryWrite { key: &built_key, kind: Kind::Put, value: &built });
        }
        let (last_key, last_value) =
            (crate::sm::last_mark_key(self.range), { crate::sm::encode_hlc(ctx.ts) });
        writes.push(EntryWrite { key: &last_key, kind: Kind::Put, value: &last_value });
        // A version whose order applied and that still waits to retire what it replaced embeds
        // again: the vectors of the earlier definition serve no search of the new one, so what
        // it replaced retires now and its bytes leave the live bytes.
        let retiring = self.derived.retiring.get(&index);
        let rebuilt: Vec<((Hlc, Vec<u8>), u64)> = added
            .iter()
            .filter_map(|id| retiring.and_then(|r| r.get(id)).map(|t| (id.clone(), t.retired)))
            .collect();
        let live = self.live_after_derived(ctx, 0, rebuilt.iter().map(|(_, b)| *b).sum());
        let (live_key, live_value) = (crate::sm::live_key(self.range), live.to_be_bytes());
        if !rebuilt.is_empty() {
            writes.push(EntryWrite { key: &live_key, kind: Kind::Put, value: &live_value });
        }
        self.write(ctx.index, ctx.ts, &writes)?;
        self.last_mark = self.last_mark.max(ctx.ts);
        let ids: Vec<(Hlc, Vec<u8>)> = rebuilt.into_iter().map(|(id, _)| id).collect();
        self.retire_before(index, &ids, ctx)?;
        self.live = live;
        if let Some(r) = self.derived.retiring.get_mut(&index) {
            r.retain(|id, _| !ids.contains(id));
        }
        for id in added {
            self.derived.note(index, id, track);
        }
        if last {
            self.derived.backfilled.insert(index, definition);
        }
        Ok(RangeOutput::Applied { ts: ctx.ts })
    }

    /// Hides the derived writes of an earlier definition stored under `version` of `document`
    /// just below the entry's mark, before the first order of the new one writes its own: what
    /// the order carries as its retired bytes leaves the live bytes once the mark passes it.
    pub(super) fn hide_stale(
        &mut self,
        index: u64,
        document: &[u8],
        version: Hlc,
        ctx: &ApplyCtx,
    ) -> Result<(), ApplyError> {
        if ctx.index <= self.in_files {
            return Ok(());
        }
        let start = KeyBuilder::derived(index, document, version, 0);
        let end = KeyBuilder::derived(index, document, version, RETIRING);
        self.lsm
            .borrow_mut()
            .delete_range(self.range, ctx.index, start.as_bytes(), end.as_bytes(), below(ctx.ts))
            .map_err(|e| ApplyError(format!("range {}: entry {}: {e}", self.range.0, ctx.index)))
    }

    /// The local keys a split at `new_range` adds: the indexes this range built, for the new one.
    pub(in crate::sm) fn split_backfilled(&self, new_range: GroupId) -> Vec<(Vec<u8>, Vec<u8>)> {
        let built = self.derived.backfilled.iter();
        built.map(|(i, d)| (backfilled_key(new_range, *i), d.to_be_bytes().to_vec())).collect()
    }

    /// What a merge takes from this range as its right range: the indexes it built.
    pub(in crate::sm) fn own_backfilled(&self) -> Vec<(u64, u64)> {
        self.derived.backfilled.iter().map(|(i, d)| (*i, *d)).collect()
    }

    /// The local keys of the indexes this range built that a merge with a right range that built
    /// `right` drops: those the right range did not build with the same definition.
    pub(in crate::sm) fn merge_unbuilt(&self, right: &[(u64, u64)]) -> Vec<Vec<u8>> {
        let same = |i: &u64, d: &u64| right.iter().any(|(ri, rd)| ri == i && rd == d);
        let built = self.derived.backfilled.iter().filter(|(i, d)| !same(i, d));
        built.map(|(i, _)| backfilled_key(self.range, *i)).collect()
    }

    /// After a merge: the range keeps the builds both halves had.
    pub(in crate::sm) fn absorb_backfilled(&mut self, right: &[(u64, u64)]) {
        let same = |i: &u64, d: &u64| right.iter().any(|(ri, rd)| ri == i && rd == d);
        self.derived.backfilled.retain(|i, d| same(i, d));
    }
}
