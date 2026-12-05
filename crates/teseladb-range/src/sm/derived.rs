//! The derived writes of a range (026 FR-065 to FR-070, `contracts/derived-writes.md`): the
//! `DerivedWrite` command, its keys in the space `05 · index · document · version · ordinal`, the
//! embedding mark of each index (local key `12`) and the versions still waiting for their order.
//!
//! The range learns which versions need an order from its host's [`EmbedCatalog`] when it applies
//! a write: each such version is pending under local key `13 · index · version · document`, whose
//! value is the next ordinal the version waits for, until the last order of the version applies.
//! The embedding mark of an index is just below the oldest pending version, or the range's last
//! mark when none is pending: it only goes up to the oldest committed version that lacks its
//! order, and it counts a version another one replaced. Applying reads nothing from the disk, so
//! every rule depends on the state the log built, the same on every replica:
//!
//! - an order of a version that is not pending, or a chunk below the ordinal the version waits
//!   for, is a duplicate and is discarded;
//! - a copy whose origin is still pending (it has no vectors applied) is discarded; the leader
//!   proposes a copy only when the origin's vectors have the same digest;
//! - an order of an index the catalog does not hold, or of another definition, is discarded.
//!
//! The vectors of a version reach the indexer with their version once its last chunk applies
//! ([`RangeSm::take_derived`]).

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use teseladb_embed::derived::{
    CONTENT_COPY, CONTENT_NONE, CONTENT_PASSAGES, CONTENT_TERMS, Content, DerivedWrite, Header,
    Passage, Reason, TermPassage,
};
use teseladb_hlc::Hlc;
use teseladb_keys::KeyBuilder;
use teseladb_lsm::{EntryWrite, Kind, Lsm, LsmError, Step};
use teseladb_multiraft::{ApplyCtx, ApplyError};
use teseladb_types::GroupId;

use super::{
    NEWEST, RangeOutput, RangeSm, decode_hlc, embed_mark_interval, embed_mark_key, encode_hlc,
    last_mark_key, local_key,
};

/// Local keys of the versions waiting for their derived write (026 FR-069):
/// `00 · range · 13 · index · version · document`, with the next ordinal the version waits for.
const PENDING: u8 = 0x13;

/// The next ordinal of a version whose last order applied before the mark passed it: once the
/// mark does, the derived writes of the versions it replaced retire (026 FR-066).
const RETIRING: u32 = u32::MAX;
/// [`RETIRING`] as the stored value of its local key.
const RETIRING_VALUE: [u8; 4] = RETIRING.to_be_bytes();

/// The first byte of a derived write's stored value: under the data spaces the first byte of a
/// value is its type, and no other value of the storage takes this one.
pub const DERIVED_VALUE: u8 = 0x20;

/// The index's shape as its host's catalog holds it now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IndexShape {
    /// The version of its definition.
    pub definition: u64,
    /// The dimensions of its vectors.
    pub dims: usize,
}

/// What a range asks its host about the search indexes of levels 2 and 3 of its collections.
pub trait EmbedCatalog {
    /// The shape of `index`; `None` once it was dropped.
    fn shape(&self, index: u64) -> Option<IndexShape>;
    /// Adds to `out` the indexes that need a vector for this version of `key`.
    fn embeds(&self, key: &[u8], value_type: u8, value: &[u8], out: &mut Vec<u64>);
}

/// What a version hands to the indexer once its last order applied.
#[derive(Clone, Debug, PartialEq)]
pub enum Delivered {
    /// Its passages with their vectors.
    Passages(Vec<Passage>),
    /// Its passages with their terms.
    Terms(Vec<TermPassage>),
    /// The vectors of the earlier version at this mark.
    Copy(Hlc),
    /// No vector, with its reason.
    NoVector(Reason),
}

/// The vectors of one version of a document for one index, as the indexer takes them.
#[derive(Clone, Debug, PartialEq)]
pub struct Delivery {
    /// The search index.
    pub index: u64,
    /// The document's key.
    pub document: Vec<u8>,
    /// The version: its commit mark.
    pub version: Hlc,
    /// What it carries.
    pub delivered: Delivered,
}

/// A version waiting for its order: its mark and document.
type Waiting = (Hlc, Vec<u8>);

/// What a range keeps of its derived writes.
#[derive(Default)]
pub(crate) struct Derived {
    catalog: Option<Rc<dyn EmbedCatalog>>,
    /// Per index, the versions waiting for their order and the next ordinal each waits for.
    pending: BTreeMap<u64, BTreeMap<Waiting, u32>>,
    /// Per index, the versions whose last order applied and that the mark has not passed: once
    /// it does, the derived writes of the versions they replaced retire.
    retiring: BTreeMap<u64, BTreeSet<Waiting>>,
    /// The indexes the range has a mark for.
    marks: BTreeMap<u64, Hlc>,
    /// The passages of the chunks applied of versions whose last chunk has not come.
    partial: BTreeMap<(u64, Waiting), Delivered>,
    /// What the indexer has not taken yet.
    deliveries: Vec<Delivery>,
}

/// The local key of a pending version.
fn pending_key(range: GroupId, index: u64, version: Hlc, document: &[u8]) -> Vec<u8> {
    let mut k = local_key(range, PENDING);
    k.extend_from_slice(&index.to_be_bytes());
    k.extend_from_slice(&encode_hlc(version));
    k.extend_from_slice(document);
    k
}

/// Bytes of a pending version's local key before its document.
const PENDING_HEAD: usize = 10 + 8 + 12;

/// The index, version and document of a pending version's local key.
fn pending_of(key: &[u8]) -> Option<(u64, Hlc, Vec<u8>)> {
    let index = u64::from_be_bytes(key.get(10..18)?.try_into().ok()?);
    let version = decode_hlc(key.get(18..PENDING_HEAD)?)?;
    Some((index, version, key[PENDING_HEAD..].to_vec()))
}

/// The mark just below `t`.
fn below(t: Hlc) -> Hlc {
    match (t.physical, t.logical) {
        (0, 0) => t,
        (p, 0) => Hlc { physical: p - 1, logical: u32::MAX },
        (p, l) => Hlc { physical: p, logical: l - 1 },
    }
}

/// Local keys with their stored values.
type LocalPairs = Vec<(Vec<u8>, Vec<u8>)>;

/// Reads the local keys of `[start, end)` at their last version; `wait` runs the I/O a missing
/// block needs and says whether to go on (`false`: `Ok(None)`, try again later).
fn scan_local(
    lsm: &RefCell<Lsm>,
    (start, end): (Vec<u8>, Vec<u8>),
    wait: &mut dyn FnMut(&RefCell<Lsm>) -> bool,
) -> Result<Option<LocalPairs>, LsmError> {
    let mut cursor = lsm.borrow().view().scan(&start, &end, NEWEST);
    let mut out = Vec::new();
    loop {
        let step = cursor.next(&mut lsm.borrow_mut());
        match step {
            Step::Item(i) => out.push((i.key.clone(), i.value.to_vec())),
            Step::Done => return Ok(Some(out)),
            Step::Failed(e) => return Err(e),
            Step::Miss(_) if wait(lsm) => {}
            Step::Miss(_) => return Ok(None),
        }
    }
}

impl Derived {
    /// The pending versions and marks range `range` keeps in the LSM.
    pub(super) fn load(
        lsm: &RefCell<Lsm>,
        range: GroupId,
        wait: &mut dyn FnMut(&RefCell<Lsm>) -> bool,
    ) -> Result<Option<Derived>, LsmError> {
        let pending_span = (local_key(range, PENDING), local_key(range, PENDING + 1));
        let (Some(waiting), Some(marked)) = (
            scan_local(lsm, pending_span, wait)?,
            scan_local(lsm, embed_mark_interval(range), wait)?,
        ) else {
            return Ok(None);
        };
        let mut d = Derived::default();
        for (key, value) in waiting {
            let (Some((index, version, document)), Ok(next)) =
                (pending_of(&key), <[u8; 4]>::try_from(value.as_slice()))
            else {
                continue;
            };
            d.note(index, (version, document), u32::from_be_bytes(next));
        }
        for (key, value) in marked {
            if let Some(m) = crate::local_keys::embed_mark_of(&key, &value) {
                d.marks.insert(m.index, m.mark);
            }
        }
        Ok(Some(d))
    }

    /// The local keys and values of the versions of `puts` that need an order, at `version`.
    pub(super) fn pending_writes<'a>(
        &self,
        range: GroupId,
        version: Hlc,
        puts: impl Iterator<Item = (&'a [u8], u8, &'a [u8])>,
    ) -> Vec<(u64, Vec<u8>, Vec<u8>)> {
        let Some(catalog) = &self.catalog else { return Vec::new() };
        let mut out = Vec::new();
        let mut indexes = Vec::new();
        for (key, value_type, value) in puts {
            indexes.clear();
            catalog.embeds(key, value_type, value, &mut indexes);
            for index in &indexes {
                out.push((*index, key.to_vec(), pending_key(range, *index, version, key)));
            }
        }
        out
    }

    /// Every version the range tracks with its index and its local key's value: the next ordinal
    /// of a pending one, [`RETIRING`] for a retiring one.
    fn tracked(&self) -> impl Iterator<Item = (u64, &Waiting, u32)> {
        let pending = self.pending.iter().flat_map(|(i, w)| w.iter().map(|(id, n)| (*i, id, *n)));
        let retiring =
            self.retiring.iter().flat_map(|(i, r)| r.iter().map(|id| (*i, id, RETIRING)));
        pending.chain(retiring)
    }

    /// Notes a version of `index` with the next ordinal it waits for, or as retiring.
    fn note(&mut self, index: u64, id: Waiting, next: u32) {
        match next {
            RETIRING => {
                self.retiring.entry(index).or_default().insert(id);
            }
            _ => {
                self.pending.entry(index).or_default().insert(id, next);
            }
        }
    }

    /// Notes the versions [`Derived::pending_writes`] gave as pending.
    pub(super) fn note_pending(&mut self, version: Hlc, added: Vec<(u64, Vec<u8>, Vec<u8>)>) {
        for (index, document, _) in added {
            self.pending.entry(index).or_default().insert((version, document), 0);
        }
    }
}

/// Zero bytes: the value of a version that waits for its first ordinal.
pub(super) const FIRST_ORDINAL: [u8; 4] = [0; 4];

impl RangeSm {
    /// Sets the catalog the range asks which versions need an order and which indexes exist.
    pub fn set_embed_catalog(&mut self, catalog: Rc<dyn EmbedCatalog>) {
        self.derived.catalog = Some(catalog);
    }

    /// The embedding mark of `index` in the range (026 FR-044): just below its oldest version
    /// that lacks its order, or the range's last mark when none does.
    pub fn embed_mark(&self, index: u64) -> Hlc {
        self.derived
            .pending
            .get(&index)
            .and_then(|p| p.keys().next())
            .map_or(self.last_mark, |(v, _)| below(*v))
    }

    /// The indexes of the range with a mark or a version waiting for its order.
    pub fn embed_indexes(&self) -> Vec<u64> {
        let all: BTreeSet<u64> =
            self.derived.marks.keys().chain(self.derived.pending.keys()).copied().collect();
        all.into_iter().collect()
    }

    /// The vectors of the versions whose last order applied since the last call, for the indexer.
    pub fn take_derived(&mut self) -> Vec<Delivery> {
        std::mem::take(&mut self.derived.deliveries)
    }

    /// `DerivedWrite` (026 FR-065): applies the order of `body` by the rules of the contract.
    pub(super) fn apply_derived(
        &mut self,
        body: &[u8],
        ctx: &ApplyCtx,
    ) -> Result<RangeOutput, ApplyError> {
        let fail = |e: &dyn std::fmt::Display| {
            ApplyError(format!("range {}: entry {}: {e}", self.range.0, ctx.index))
        };
        let (h, first, _) = Header::decode(body).map_err(|e| fail(&e))?;
        let shape = self.derived.catalog.as_ref().and_then(|c| c.shape(h.index));
        let Some(shape) = shape.filter(|s| s.definition == h.definition) else {
            return Ok(RangeOutput::DerivedDiscarded);
        };
        let w = DerivedWrite::decode(body, shape.dims).map_err(|e| fail(&e))?;
        let id = (h.version, h.document.clone());
        let Some(next) = self.derived.pending.get(&h.index).and_then(|p| p.get(&id)).copied()
        else {
            return Ok(RangeOutput::DerivedDiscarded);
        };
        let origin_pending = |from: Hlc| {
            from >= h.version
                || self
                    .derived
                    .pending
                    .get(&h.index)
                    .is_some_and(|p| p.contains_key(&(from, h.document.clone())))
        };
        let duplicate = first < next || (next > 0 && !matches!(w.content, Content::Passages(_)));
        if duplicate || matches!(w.content, Content::Copy(from) if origin_pending(from)) {
            return Ok(RangeOutput::DerivedDiscarded);
        }
        self.write_derived(&w, ctx)?;
        Ok(RangeOutput::Applied { ts: ctx.ts })
    }

    /// Writes the keys of order `w`, moves its version's pending state and, with its last chunk,
    /// the mark, and hands the version to the indexer.
    fn write_derived(&mut self, w: &DerivedWrite, ctx: &ApplyCtx) -> Result<(), ApplyError> {
        let h = &w.header;
        let stored = stored_values(w);
        let keys: Vec<Vec<u8>> = stored
            .iter()
            .map(|(ordinal, _)| KeyBuilder::derived(h.index, &h.document, h.version, *ordinal))
            .map(|k| k.as_bytes().to_vec())
            .collect();
        let next = stored.iter().map(|(o, _)| o.saturating_add(1)).max().unwrap_or(0);
        let waiting = pending_key(self.range, h.index, h.version, &h.document);
        let next_value = next.to_be_bytes();
        let mut writes: Vec<EntryWrite<'_>> = keys
            .iter()
            .zip(&stored)
            .map(|(k, (_, v))| EntryWrite { key: k, kind: Kind::Put, value: v })
            .collect();
        let id = (h.version, h.document.clone());
        let mut after = self.derived.pending.get(&h.index).cloned().unwrap_or_default();
        let mut retiring = self.derived.retiring.get(&h.index).cloned().unwrap_or_default();
        match w.last {
            true => {
                after.remove(&id);
                retiring.insert(id.clone());
            }
            false => {
                after.insert(id.clone(), next);
            }
        }
        let mark = after.keys().next().map_or(ctx.ts.max(self.last_mark), |(v, _)| below(*v));
        // The versions the mark passed retire what they replaced (026 FR-066).
        let retired: Vec<Waiting> =
            retiring.iter().take_while(|(v, _)| *v <= mark).cloned().collect();
        retiring.retain(|(v, _)| *v > mark);
        let retired_keys: Vec<Vec<u8>> = retired
            .iter()
            .filter(|r| **r != id)
            .map(|(v, d)| pending_key(self.range, h.index, *v, d))
            .collect();
        let own = match (w.last, retiring.contains(&id)) {
            (false, _) => EntryWrite { key: &waiting, kind: Kind::Put, value: &next_value },
            (true, true) => EntryWrite { key: &waiting, kind: Kind::Put, value: &RETIRING_VALUE },
            (true, false) => EntryWrite { key: &waiting, kind: Kind::Delete, value: &[] },
        };
        writes.push(own);
        writes.extend(retired_keys.iter().map(|k| EntryWrite {
            key: k,
            kind: Kind::Delete,
            value: &[],
        }));
        let (mark_key, mark_value) = (embed_mark_key(self.range, h.index), encode_hlc(mark));
        let (last_key, last_value) = (last_mark_key(self.range), encode_hlc(ctx.ts));
        writes.push(EntryWrite { key: &mark_key, kind: Kind::Put, value: &mark_value });
        writes.push(EntryWrite { key: &last_key, kind: Kind::Put, value: &last_value });
        self.write(ctx.index, ctx.ts, &writes)?;
        self.retire_before(h.index, &retired, ctx)?;
        self.last_mark = self.last_mark.max(ctx.ts);
        self.derived.pending.insert(h.index, after);
        self.derived.retiring.insert(h.index, retiring);
        self.derived.marks.insert(h.index, mark);
        self.deliver(w, id);
        Ok(())
    }

    /// Puts the derived writes of every version before each of `retired` under a range tombstone
    /// at the entry's mark: reads at and past it no longer see them, and the compaction that
    /// follows `SetGcThreshold` drops them once the threshold passes the mark, when the document's
    /// version they belong to is retired too (026 FR-066). A document key is self-delimiting (its
    /// `_id` is escaped and terminated), so the span holds no other document's writes.
    fn retire_before(
        &mut self,
        index: u64,
        retired: &[Waiting],
        ctx: &ApplyCtx,
    ) -> Result<(), ApplyError> {
        if ctx.index <= self.in_files {
            return Ok(());
        }
        const ZERO: Hlc = Hlc { physical: 0, logical: 0 };
        for (version, document) in retired {
            let start = KeyBuilder::derived(index, document, ZERO, 0);
            let end = KeyBuilder::derived(index, document, *version, 0);
            self.lsm
                .borrow_mut()
                .delete_range(self.range, ctx.index, start.as_bytes(), end.as_bytes(), ctx.ts)
                .map_err(|e| {
                    ApplyError(format!("range {}: entry {}: {e}", self.range.0, ctx.index))
                })?;
        }
        Ok(())
    }

    /// Keeps the chunk of `w` and, with its last one, hands the version to the indexer.
    fn deliver(&mut self, w: &DerivedWrite, id: Waiting) {
        let key = (w.header.index, id);
        let delivered = match (&w.content, self.derived.partial.remove(&key)) {
            (Content::Passages(p), Some(Delivered::Passages(mut before))) => {
                before.extend(p.iter().cloned());
                Delivered::Passages(before)
            }
            (Content::Terms(t), Some(Delivered::Terms(mut before))) => {
                before.extend(t.iter().cloned());
                Delivered::Terms(before)
            }
            (Content::Passages(p), _) => Delivered::Passages(p.clone()),
            (Content::Terms(t), _) => Delivered::Terms(t.clone()),
            (Content::Copy(from), _) => Delivered::Copy(*from),
            (Content::NoVector(r), _) => Delivered::NoVector(*r),
        };
        if !w.last {
            self.derived.partial.insert(key, delivered);
            return;
        }
        let (index, (version, document)) = key;
        self.derived.deliveries.push(Delivery { index, document, version, delivered });
    }

    /// The writes a split at `at` adds for the embedding (026 FR-044): the new range takes the
    /// pending versions of its documents and each index's mark as this range has it.
    pub(super) fn split_embed_writes(
        &self,
        at: &[u8],
        new_range: GroupId,
    ) -> Vec<(Vec<u8>, Kind, Vec<u8>)> {
        let mut out = Vec::new();
        for (index, (version, document), next) in self.derived.tracked() {
            if document.as_slice() < at {
                continue;
            }
            let own = pending_key(self.range, index, *version, document);
            out.push((own, Kind::Delete, Vec::new()));
            let moved = pending_key(new_range, index, *version, document);
            out.push((moved, Kind::Put, next.to_be_bytes().to_vec()));
        }
        out.extend(
            crate::local_keys::embed_mark_writes(new_range, &self.own_embed_marks())
                .into_iter()
                .map(|(k, v)| (k, Kind::Put, v)),
        );
        out
    }

    /// After a split at `at`: this range keeps the pending versions of its own documents.
    pub(super) fn keep_embed_below(&mut self, at: &[u8]) {
        for waiting in self.derived.pending.values_mut() {
            waiting.retain(|(_, document), _| document.as_slice() < at);
        }
        for retiring in self.derived.retiring.values_mut() {
            retiring.retain(|(_, document)| document.as_slice() < at);
        }
        self.derived.partial.retain(|(_, (_, document)), _| document.as_slice() < at);
    }

    /// The embedding marks of the range, one per index it knows.
    fn own_embed_marks(&self) -> Vec<crate::local_keys::EmbedMark> {
        self.embed_indexes()
            .into_iter()
            .map(|index| crate::local_keys::EmbedMark { index, mark: self.embed_mark(index) })
            .collect()
    }

    /// What a merge takes from this range as its right range (026 FR-066, 005
    /// `range-commands.md`): its marks and its versions waiting for their order, with the next
    /// ordinal each waits for.
    #[must_use]
    pub fn absorbed_embed(&self) -> crate::command::AbsorbedEmbed {
        let halfway = self
            .derived
            .tracked()
            .map(|(index, (version, document), next)| crate::command::Halfway {
                index,
                version: *version,
                document: document.clone(),
                next,
            })
            .collect();
        crate::command::AbsorbedEmbed { marks: self.own_embed_marks(), halfway }
    }

    /// The local keys a merge writes for the embedding: per index the smaller of the two marks,
    /// and the right range's versions waiting for their order under this range's prefix.
    pub(super) fn merge_embed_writes(
        &self,
        right: &crate::command::AbsorbedEmbed,
    ) -> (Vec<crate::local_keys::EmbedMark>, Vec<(Vec<u8>, Vec<u8>)>) {
        let marks = crate::local_keys::merge_embed_marks(&self.own_embed_marks(), &right.marks);
        let mut writes = crate::local_keys::embed_mark_writes(self.range, &marks);
        for h in &right.halfway {
            let key = pending_key(self.range, h.index, h.version, &h.document);
            writes.push((key, h.next.to_be_bytes().to_vec()));
        }
        (marks, writes)
    }

    /// After a merge: the range waits for the right range's versions too.
    pub(super) fn absorb_embed(
        &mut self,
        marks: Vec<crate::local_keys::EmbedMark>,
        right: &crate::command::AbsorbedEmbed,
    ) {
        for h in &right.halfway {
            self.derived.note(h.index, (h.version, h.document.clone()), h.next);
        }
        self.derived.marks = marks.into_iter().map(|m| (m.index, m.mark)).collect();
    }

    /// The intervals of the derived writes of the range's documents, one per index it knows.
    pub(super) fn derived_intervals(&self) -> Vec<(Vec<u8>, Vec<u8>)> {
        self.embed_indexes()
            .into_iter()
            .map(|index| teseladb_keys::space::derived_span(index, &self.start, &self.end))
            .collect()
    }

    /// The intervals of the derived writes of the indexes the range knows and its catalog no
    /// longer holds: dropping an index retires all of its derived writes (026 FR-066).
    pub(super) fn dropped_intervals(&self) -> Vec<(Vec<u8>, Vec<u8>)> {
        let Some(catalog) = &self.derived.catalog else { return Vec::new() };
        self.embed_indexes()
            .into_iter()
            .filter(|index| catalog.shape(*index).is_none())
            .map(|index| teseladb_keys::space::derived_span(index, &self.start, &self.end))
            .collect()
    }
}

/// The ordinal and stored value of each key an order writes: one per passage, or ordinal 0 for a
/// copy or «no vector». A value is [`DERIVED_VALUE`], the content byte and the content: a
/// passage's `start` and `end` (u32, big-endian) and its vector or terms in little-endian.
fn stored_values(w: &DerivedWrite) -> Vec<(u32, Vec<u8>)> {
    match &w.content {
        Content::Passages(passages) => passages
            .iter()
            .map(|p| {
                let mut v = vec![DERIVED_VALUE, CONTENT_PASSAGES];
                v.extend_from_slice(&p.start.to_be_bytes());
                v.extend_from_slice(&p.end.to_be_bytes());
                p.vector.iter().for_each(|x| v.extend_from_slice(&x.to_le_bytes()));
                (p.ordinal, v)
            })
            .collect(),
        Content::Terms(passages) => passages
            .iter()
            .map(|p| {
                let mut v = vec![DERIVED_VALUE, CONTENT_TERMS];
                v.extend_from_slice(&p.start.to_be_bytes());
                v.extend_from_slice(&p.end.to_be_bytes());
                for (term, weight) in &p.terms {
                    let len = u32::try_from(term.len()).unwrap_or(u32::MAX);
                    v.extend_from_slice(&len.to_be_bytes());
                    v.extend_from_slice(term.as_bytes());
                    v.extend_from_slice(&weight.to_le_bytes());
                }
                (p.ordinal, v)
            })
            .collect(),
        Content::Copy(from) => {
            vec![(0, [&[DERIVED_VALUE, CONTENT_COPY][..], &encode_hlc(*from)].concat())]
        }
        Content::NoVector(reason) => vec![(0, vec![DERIVED_VALUE, CONTENT_NONE, *reason as u8])],
    }
}
