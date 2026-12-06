//! The learned sparse vectors of the segments (026 FR-095, `contracts/derived-writes.md`): the terms of each
//! version of a document with text in an `autoEmbedSparse` field come from the leader's derived writes, which the
//! replica delivers by version ([`Indexer::apply_terms`]); until they come the version waits
//! ([`Indexer::waiting_terms`]), and terms of a version the index no longer holds are left out.

use teseladb_bson::Document;

use super::Indexer;
use crate::definition::Definition;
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

/// The texts of the `autoEmbedSparse` fields of `definition` with text in `doc`, in the order the definition names
/// them: what the leader expands, the text of position `i` giving the passage of ordinal `i` that
/// [`Indexer::apply_terms`] takes.
#[must_use]
pub fn sparse_texts(definition: &Definition, doc: &Document) -> Vec<String> {
    let mut fields = Vec::new();
    crate::index::sparse::sparse_fields(&definition.mappings, "", &mut fields);
    fields
        .iter()
        .filter_map(|(_, f)| text_of(value_at(doc, &f.source)).map(str::to_owned))
        .collect()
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
            self.note_version(&key, version, doc.as_ref());
            changes.push((key, doc));
        }
        self.apply(changes)
    }

    /// Notes that `version` of the document of `key` is the one the next apply brings: with text in an
    /// `autoEmbedSparse` field it waits for its terms. What [`Indexer::apply_versions`] does before it applies, for
    /// a caller that applies with an embedding source.
    pub fn note_version(&mut self, key: &[u8], version: Hlc, doc: Option<&Document>) {
        match doc.is_some_and(|d| !self.sparse_paths_of(d).is_empty()) {
            true => self.sparse_versions.insert(key.to_vec(), (version, true)),
            false => self.sparse_versions.remove(key),
        };
    }

    /// The oldest version that waits for its terms.
    pub fn oldest_waiting_terms(&self) -> Option<Hlc> {
        self.sparse_versions.values().filter(|(_, waits)| *waits).map(|(v, _)| *v).min()
    }

    /// The models of its `autoEmbedSparse` fields, as the catalog lists them, each once.
    pub fn sparse_models(&self) -> Vec<&str> {
        let mut models: Vec<&str> = Vec::new();
        for (_, f) in &self.sparse {
            if !models.contains(&f.catalog_name()) {
                models.push(f.catalog_name());
            }
        }
        models
    }

    /// Whether it has automatic embedding fields of dense vectors, which embed where it indexes.
    pub fn has_dense_fields(&self) -> bool {
        !self.embedded.is_empty()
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
