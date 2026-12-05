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
//! is linked.

use std::collections::BTreeMap;

use teseladb_bson::{Document, Value};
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

/// What the index keeps of the versions and vectors that are not linked together yet.
#[derive(Clone, Debug, Default)]
pub(super) struct DerivedState {
    /// Per document, its newest version, waiting for its vectors.
    waiting: BTreeMap<Vec<u8>, (Hlc, Document)>,
    /// Vectors of versions that are not linked: they came before their version, or the version
    /// was replaced before they came and a copy may still name them.
    held: BTreeMap<(Vec<u8>, Hlc), Vec<PassageVector>>,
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
                self.link_version(key, version, doc, Vec::new());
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
                DerivedContent::Passages(p) => p,
                DerivedContent::NoVector => Vec::new(),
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
        self.fields.iter().filter(|f| f.auto.is_some()).any(|f| {
            let value = value_at(doc, &f.path);
            text_of(value).is_some() || matches!(value, Some(Value::Array(_)))
        })
    }

    /// The vectors of version `from` of `key`: held, or those of the linked version.
    fn vectors_of_version(&self, key: &[u8], from: Hlc) -> Vec<PassageVector> {
        if let Some(p) = self.derived.held.get(&(key.to_vec(), from)) {
            return p.clone();
        }
        if self.derived.linked.get(key) != Some(&from) {
            return Vec::new();
        }
        let path = self.fields.iter().find(|f| f.auto.is_some()).map(|f| f.path.clone());
        path.map_or_else(Vec::new, |p| self.passages(key, &p))
    }

    /// Links version `version` of `key` with `passages` in its first automatic embedding field,
    /// in place of the version linked before, and forgets the vectors of earlier versions.
    fn link_version(
        &mut self,
        key: Vec<u8>,
        version: Hlc,
        doc: Document,
        passages: Vec<PassageVector>,
    ) {
        let fields = std::mem::take(&mut self.fields);
        let mut slots: Slots = vec![Vec::new(); fields.len()];
        if let Some(i) = fields.iter().position(|f| f.auto.is_some()) {
            slots[i] = passages;
        }
        if let Some(s) = self.segment_of(&key) {
            s.bury(&key);
            s.link(&fields, key.clone(), doc, &mut slots);
        }
        self.fields = fields;
        self.derived.held.retain(|(k, v), _| *k != key || *v > version);
        self.derived.linked.insert(key, version);
    }
}
