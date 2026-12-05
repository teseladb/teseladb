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
}

impl VectorIndexer {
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
        self.settle();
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
        self.settle();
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
        if let Some(s) = self.segment_of(&key) {
            s.bury(&key);
            // The tenant's cap on passages per index is not applied to vectors that come in derived writes yet
            // (026 FR-071): nothing is held back here.
            s.link(&fields, (key.clone(), doc), &mut slots, false);
        }
        self.fields = fields;
        self.derived.held.retain(|(k, v), _| *k != key || *v > version);
        self.derived.linked.insert(key, version);
    }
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
