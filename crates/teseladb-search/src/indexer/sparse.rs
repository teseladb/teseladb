//! The learned sparse vectors of the segments (026 FR-095, `contracts/derived-writes.md`): the terms of each
//! version of a document with text in an `autoEmbedSparse` field come from the leader's derived writes, which the
//! replica delivers by version ([`Indexer::apply_terms`]); until they come the version waits
//! ([`Indexer::waiting_terms`]), and terms of a version the index no longer holds are left out.

use teseladb_bson::Document;

use super::Indexer;
use crate::embed_source::text_of;
use crate::index::IndexError;
use crate::query::search::value_at;
use teseladb_keys::Hlc;

/// The terms of one version of a document, as its derived writes bring them.
#[derive(Clone, Debug, PartialEq)]
pub struct DerivedTerms {
    /// The document's key.
    pub key: Vec<u8>,
    /// The version.
    pub version: Hlc,
    /// One passage per `autoEmbedSparse` field with text, in the order the definition names them.
    pub passages: Vec<TermsPassage>,
}

/// The terms of one field of a version.
#[derive(Clone, Debug, PartialEq)]
pub struct TermsPassage {
    /// Its ordinal among the version's passages.
    pub ordinal: u32,
    /// The terms with their weights.
    pub terms: Vec<(String, f32)>,
}

impl Indexer {
    /// The paths of the `autoEmbedSparse` fields with text in `doc`, in the order the definition names them: the
    /// fields whose terms the passages of a version bring, by ordinal.
    fn sparse_paths_of(&self, doc: &Document) -> Vec<String> {
        self.sparse
            .iter()
            .filter(|(_, f)| text_of(value_at(doc, &f.source)).is_some())
            .map(|(path, _)| path.clone())
            .collect()
    }

    /// Applies the newest version of some keys with its mark, as [`Indexer::apply`] does; a version with text in an
    /// `autoEmbedSparse` field waits for its terms.
    ///
    /// # Errors
    ///
    /// An analyzer failed on a text.
    pub fn apply_versions(
        &mut self,
        versions: impl IntoIterator<Item = (Vec<u8>, Hlc, Option<Document>)>,
    ) -> Result<(), IndexError> {
        let mut changes = Vec::new();
        for (key, version, doc) in versions {
            let waits = doc.as_ref().is_some_and(|d| !self.sparse_paths_of(d).is_empty());
            match waits {
                true => self.sparse_versions.insert(key.clone(), (version, true)),
                false => self.sparse_versions.remove(&key),
            };
            changes.push((key, doc));
        }
        self.apply(changes)
    }

    /// The versions that wait for their terms, in key order.
    pub fn waiting_terms(&self) -> Vec<(Vec<u8>, Hlc)> {
        self.sparse_versions
            .iter()
            .filter(|(_, (_, waits))| *waits)
            .map(|(k, (v, _))| (k.clone(), *v))
            .collect()
    }

    /// Gives each version of `delivered` the index holds now its terms, field by field.
    pub fn apply_terms(&mut self, delivered: impl IntoIterator<Item = DerivedTerms>) {
        for d in delivered {
            if self.sparse_versions.get(&d.key) != Some(&(d.version, true)) {
                continue;
            }
            let Some(doc) = self.document_of(&d.key).cloned() else { continue };
            let paths = self.sparse_paths_of(&doc);
            let Some(s) = self.segment_of(&d.key) else { continue };
            for p in d.passages {
                if let Some(path) = usize::try_from(p.ordinal).ok().and_then(|i| paths.get(i)) {
                    s.index.put_terms(&d.key, path, p.terms);
                }
            }
            self.sparse_versions.insert(d.key, (d.version, false));
        }
    }

    /// The terms of the `autoEmbedSparse` field at `path` of the document of `key`, as its segment keeps them.
    pub fn terms_of(&self, key: &[u8], path: &str) -> Option<&[(String, f32)]> {
        self.segments.iter().find_map(|s| s.index.terms_of(key, path))
    }
}
