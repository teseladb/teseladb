//! The vectors of an index of levels 2 and 3 (026 FR-044, FR-065, FR-068,
//! `contracts/derived-writes.md`): they come from the range's derived writes, each with the
//! version of its document, and not from an embedding job on the core.
//!
//! A version of a document with text in an automatic embedding field waits for its vectors; until
//! they arrive the segment keeps the version it has linked, with its vectors, so a search still
//! finds the document by the replaced version. A version without such text, and a deletion, take
//! effect at once. Vectors may arrive before their version (the range hands them out when its
//! order applies, the document reaches the indexer with the range's changes) and then wait for it.
//! A copy takes the vectors of the version it names, which the indexer keeps until a later version
//! is linked. The ordinals of a version go field by field in the order of the definition, and the
//! indexer gives each field its passages when it links the version.

use std::collections::BTreeMap;

use teseladb_bson::{Document, Value};
use teseladb_embed::chunk::{Strategy, chunk_array};
use teseladb_keys::Hlc;

use super::{PassageVector, Slots, VectorIndexer};
use crate::embed_source::text_of;
use crate::query::search::value_at;

/// Whether an index whose oldest version still waiting for its vectors is `oldest_waiting` holds
/// every vector a search at `target` reads (026 FR-042): no version at or below the mark waits.
#[must_use]
pub fn embedded_reached(oldest_waiting: Option<Hlc>, target: Hlc) -> bool {
    // Faulty variant (026 T114): the search answers with the vectors its segments hold, and the
    // simulator's `embed` workload finds an answer without the vectors of a version at its mark.
    #[cfg(teseladb_bug = "embed_search_without_wait")]
    return {
        let _ = (oldest_waiting, target);
        true
    };
    #[cfg(not(teseladb_bug = "embed_search_without_wait"))]
    oldest_waiting.is_none_or(|v| v > target)
}

/// What the derived writes give a version.
#[derive(Clone, Debug, PartialEq)]
pub enum DerivedContent {
    /// Its passages with their vectors.
    Passages(Vec<PassageVector>),
    /// The vectors of the earlier version at this mark.
    Copy(Hlc),
    /// No vector: the version is linked without passages.
    NoVector,
}

/// The vectors of one version of a document, as the range hands them out
/// (`RangeSm::take_derived`).
#[derive(Clone, Debug, PartialEq)]
pub struct DerivedVectors {
    /// The document's key.
    pub key: Vec<u8>,
    /// The version: its commit mark.
    pub version: Hlc,
    /// What it carries.
    pub content: DerivedContent,
}

/// The vectors of a version the indexer holds: as the derived writes number them, across the
/// fields, or already one list per field (those of a linked version a copy names).
#[derive(Clone, Debug)]
enum Held {
    /// The passages of the version in the order of their ordinals.
    Version(Vec<PassageVector>),
    /// One list per field of the definition.
    Fields(Slots),
}

/// What the index keeps of the versions and vectors that are not linked together yet.
#[derive(Clone, Debug, Default)]
pub(super) struct DerivedState {
    /// Per document, its newest version, waiting for its vectors.
    waiting: BTreeMap<Vec<u8>, (Hlc, Document)>,
    /// Vectors of versions that are not linked: they came before their version, or the version
    /// was replaced before they came and a copy may still name them.
    held: BTreeMap<(Vec<u8>, Hlc), Held>,
    /// Per document, the version linked in its segment.
    linked: BTreeMap<Vec<u8>, Hlc>,
    /// The tenant's cap and the documents it left passages of out (026 FR-071), behind a box: most
    /// indexes never have one.
    capping: Box<Capping>,
}

/// The tenant's `maxPassagesPerIndex` on the derived path (026 FR-071).
#[derive(Clone, Debug, Default)]
struct Capping {
    /// The cap as this node knows it; `None` without one.
    cap: Option<u64>,
    /// Per document the cap left passages of out, its linked version with all the passages its
    /// derived writes gave, one list per field: the index takes them again once it has room.
    capped: BTreeMap<Vec<u8>, (Hlc, Slots)>,
}

impl VectorIndexer {
    /// Sets the tenant's `maxPassagesPerIndex` the vectors of derived writes are linked under
    /// (026 FR-071): the next batch that finds room takes again the passages it left out.
    pub fn set_passage_cap(&mut self, cap: Option<u64>) {
        self.derived.capping.cap = cap;
    }

    /// Applies the versions of some documents with their commit marks: a document whose
    /// automatic embedding fields have text waits for its vectors ([`VectorIndexer::apply_derived`])
    /// and its linked version stays visible meanwhile; any other version, and a deletion
    /// (`None`), takes effect at once. A version at or below the linked one changes nothing.
    pub fn apply_versions(
        &mut self,
        changes: impl IntoIterator<Item = (Vec<u8>, Hlc, Option<Document>)>,
    ) {
        for (key, version, doc) in changes {
            if self.derived.linked.get(&key).is_some_and(|l| *l >= version) {
                continue;
            }
            let Some(doc) = doc else {
                self.derived.waiting.remove(&key);
                self.derived.held.retain(|(k, _), _| *k != key);
                self.derived.linked.remove(&key);
                self.derived.capping.capped.remove(&key);
                if let Some(s) = self.segment_of(&key) {
                    s.bury(&key);
                }
                continue;
            };
            if !self.needs_vectors(&doc) {
                self.derived.waiting.remove(&key);
                self.link_version(key, version, doc, Held::Version(Vec::new()));
                continue;
            }
            match self.derived.held.remove(&(key.clone(), version)) {
                Some(passages) => {
                    self.derived.waiting.remove(&key);
                    self.link_version(key, version, doc, passages);
                }
                None => {
                    self.derived.waiting.insert(key, (version, doc));
                }
            }
        }
        self.retake_capped();
        self.settle();
    }

    /// The versions of the documents that wait for their vectors, in key order: what a host that
    /// reads the derived writes back by version asks the ranges for.
    #[must_use]
    pub fn waiting_versions(&self) -> Vec<(Vec<u8>, Hlc)> {
        self.derived.waiting.iter().map(|(k, (v, _))| (k.clone(), *v)).collect()
    }

    /// The oldest version a document waits for its vectors at: the index has embedded every version below it
    /// (026 FR-042); `None` when no document waits.
    #[must_use]
    pub fn oldest_waiting(&self) -> Option<Hlc> {
        self.derived.waiting.values().map(|(v, _)| *v).min()
    }

    /// Takes the vectors the range's derived writes give, each with its version (026 FR-065):
    /// those of the version a document waits for replace its linked version in the segment;
    /// others wait for their version, or for a copy that names them.
    pub fn apply_derived(&mut self, delivered: impl IntoIterator<Item = DerivedVectors>) {
        for DerivedVectors { key, version, content } in delivered {
            if self.derived.linked.get(&key).is_some_and(|l| *l >= version) {
                continue;
            }
            let passages = match content {
                DerivedContent::Passages(p) => Held::Version(p),
                DerivedContent::NoVector => Held::Version(Vec::new()),
                DerivedContent::Copy(from) => self.vectors_of_version(&key, from),
            };
            let waited = self.derived.waiting.get(&key).is_some_and(|(w, _)| *w == version);
            match waited.then(|| self.derived.waiting.remove(&key)).flatten() {
                Some((_, doc)) => self.link_version(key, version, doc, passages),
                None => {
                    self.derived.held.insert((key, version), passages);
                }
            }
        }
        self.retake_capped();
        self.settle();
    }

    /// Links again, with all their passages, the documents the cap left passages of out, once
    /// the index has room for more (026 FR-071); a document still past the cap stays marked.
    fn retake_capped(&mut self) {
        if !self.retries(self.derived.capping.cap) {
            return;
        }
        for (key, (version, slots)) in std::mem::take(&mut self.derived.capping.capped) {
            if self.derived.linked.get(&key) != Some(&version) {
                continue;
            }
            let doc = self.segment_of(&key).and_then(|s| s.docs.get(&key)).map(|d| d.doc.clone());
            if let Some(doc) = doc {
                self.link_version(key, version, doc, Held::Fields(slots));
            }
        }
    }

    /// The documents marked as waiting for room whose passages the indexer no longer keeps, once
    /// the index has room (026 FR-071): a restart drops the passages it kept, and the host reads
    /// the stored derived writes of each one's linked version back ([`VectorIndexer::read_back`]).
    #[must_use]
    pub fn to_read_back(&self) -> Vec<Vec<u8>> {
        if !self.retries(self.derived.capping.cap) {
            return Vec::new();
        }
        let capped = &self.derived.capping.capped;
        let held = self.segments.iter().flat_map(|s| s.docs.iter().filter(|(_, d)| d.held));
        held.map(|(key, _)| key).filter(|key| !capped.contains_key(*key)).cloned().collect()
    }

    /// Links document `key` again at `version` with `passages`, which the stored derived writes of
    /// that version gave, under the tenant's cap; nothing once a later version is linked.
    pub fn read_back(&mut self, key: Vec<u8>, version: Hlc, passages: Vec<PassageVector>) {
        if self.derived.linked.get(&key).is_some_and(|l| *l > version) {
            return;
        }
        let doc = self.segment_of(&key).and_then(|s| s.docs.get(&key)).map(|d| d.doc.clone());
        if let Some(doc) = doc {
            self.link_version(key, version, doc, Held::Version(passages));
        }
    }

    /// Whether `doc` has text in an automatic embedding field, so its vectors come from a derived
    /// write.
    fn needs_vectors(&self, doc: &Document) -> bool {
        self.fields.iter().filter(|f| f.auto.is_some()).any(|f| has_text(value_at(doc, &f.path)))
    }

    /// The vectors of version `from` of `key`: held, or those of the linked version.
    fn vectors_of_version(&self, key: &[u8], from: Hlc) -> Held {
        if let Some(p) = self.derived.held.get(&(key.to_vec(), from)) {
            return p.clone();
        }
        if self.derived.linked.get(key) != Some(&from) {
            return Held::Version(Vec::new());
        }
        let slot = |f: &super::Field| match f.auto {
            Some(_) => self.passages(key, &f.path),
            None => Vec::new(),
        };
        Held::Fields(self.fields.iter().map(slot).collect())
    }

    /// Links version `version` of `key` with its passages in its automatic embedding fields, in
    /// place of the version linked before, and forgets the vectors of earlier versions.
    fn link_version(&mut self, key: Vec<u8>, version: Hlc, doc: Document, held: Held) {
        let fields = std::mem::take(&mut self.fields);
        let mut slots = match held {
            Held::Fields(slots) => slots,
            Held::Version(passages) => by_field(&fields, &doc, passages),
        };
        slots.resize(fields.len(), Vec::new());
        self.derived.capping.capped.remove(&key);
        if let Some(s) = self.segment_of(&key) {
            s.bury(&key);
        }
        // The tenant's cap on passages per index (026 FR-071): the passages past the room the index
        // has left are not linked, count as dropped and the document waits for room, with all of
        // them kept to take again.
        let room = self.derived.capping.cap.map(|c| c.saturating_sub(self.passages_indexed()));
        let all = room.and_then(|r| cap_slots(&mut slots, r)).map(|(all, dropped)| {
            self.tally.passages_dropped = self.tally.passages_dropped.saturating_add(dropped);
            all
        });
        let held = all.is_some();
        if let Some(s) = self.segment_of(&key) {
            s.link(&fields, (key.clone(), doc), &mut slots, held);
        }
        self.fields = fields;
        self.derived.held.retain(|(k, v), _| *k != key || *v > version);
        if let Some(all) = all {
            self.derived.capping.capped.insert(key.clone(), (version, all));
        }
        self.derived.linked.insert(key, version);
    }
}

/// Keeps in `slots` the first `room` passages, field by field in the order of the definition;
/// with more, all of them and the number left out.
fn cap_slots(slots: &mut Slots, room: u64) -> Option<(Slots, u64)> {
    let total: u64 = slots.iter().map(|s| s.len() as u64).sum();
    if total <= room {
        return None;
    }
    let all = slots.clone();
    let mut left = usize::try_from(room).unwrap_or(usize::MAX);
    for slot in slots.iter_mut() {
        let keep = slot.len().min(left);
        slot.truncate(keep);
        left -= keep;
    }
    Some((all, total - room))
}

/// The passages of a version, numbered across its fields, one list per field (026
/// `contracts/derived-writes.md`): the ordinals go field by field in the order the definition
/// names them, and a field without text has none. A field without `chunking` has one passage; one
/// cut with `array` has one per string that is not empty; a field cut by tokens has the passages
/// whose starts go up and that fit in its text, and the last field with text takes the rest.
/// Each passage gets its ordinal in its field again: its place there, or its element for `array`.
fn by_field(fields: &[super::Field], doc: &Document, passages: Vec<PassageVector>) -> Slots {
    let with_text: Vec<usize> = (0..fields.len())
        .filter(|&i| fields[i].auto.is_some() && has_text(value_at(doc, &fields[i].path)))
        .collect();
    let mut slots: Slots = vec![Vec::new(); fields.len()];
    let mut rest = passages.into_iter().peekable();
    for (n, &i) in with_text.iter().enumerate() {
        let f = &fields[i];
        let value = value_at(doc, &f.path);
        let last = n + 1 == with_text.len();
        let slot = &mut slots[i];
        match (&f.chunks, value) {
            (Some(c), Some(Value::Array(items))) if c.strategy == Strategy::Array => {
                let texts = items.iter().map(|v| match v {
                    Value::String(s) => Some(s.as_str()),
                    _ => None,
                });
                for p in chunk_array(texts).passages {
                    let Some(mut got) = rest.next() else { break };
                    got.ordinal = p.ordinal;
                    slot.push(got);
                }
            }
            (Some(_), _) => {
                let len = text_of(value).map_or(0, |t| u32::try_from(t.len()).unwrap_or(u32::MAX));
                loop {
                    let before = slot.last().map(|p| p.start);
                    let fits = |p: &PassageVector| {
                        last || (before.is_none_or(|s| p.start > s) && p.end <= len)
                    };
                    let Some(mut got) = rest.next_if(fits) else { break };
                    got.ordinal = u32::try_from(slot.len()).unwrap_or(u32::MAX);
                    slot.push(got);
                }
            }
            (None, _) => {
                if let Some(mut got) = rest.next() {
                    got.ordinal = 0;
                    slot.push(got);
                }
            }
        }
    }
    slots
}

/// Whether a field's value gives passages: a text, or an array of them.
fn has_text(value: Option<&Value>) -> bool {
    text_of(value).is_some() || matches!(value, Some(Value::Array(_)))
}
