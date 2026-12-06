//! The learned sparse vectors of a segment (026 FR-095, `contracts/embed-index.md`, «Vector disperso»): for each
//! `autoEmbedSparse` field, the terms the leader's model expanded each document's text into, with their weights, and
//! the posting list of each term with the weight of each document as its impact (011's posting lists, which the
//! `sparse` operator reads with Block-Max WAND).

use std::collections::BTreeMap;

use crate::definition::{AutoEmbedField, AutoEmbedForm, FieldMapping, Mapping, join};

/// The `autoEmbedSparse` fields of `m` under `prefix`, by the path a query names, into `out`.
pub(crate) fn sparse_fields(m: &Mapping, prefix: &str, out: &mut Vec<(String, AutoEmbedField)>) {
    for (name, types) in &m.fields {
        let path = join(prefix, name);
        for t in types {
            match t {
                FieldMapping::AutoEmbed(f) if f.form == AutoEmbedForm::SearchAutoEmbedSparse => {
                    out.push((path.clone(), f.clone()));
                }
                FieldMapping::Document(inner) => sparse_fields(inner, &path, out),
                _ => {}
            }
        }
    }
}

/// The terms of one `autoEmbedSparse` field of a segment, by document number.
#[derive(Clone, Debug, Default)]
pub(crate) struct SparseField {
    /// Each document's terms with their weights, in the order the model gave them.
    by_doc: BTreeMap<u32, Vec<(String, f32)>>,
    /// Each term's documents with the term's weight in each: its impacts.
    postings: BTreeMap<String, BTreeMap<u32, f32>>,
}

impl SparseField {
    /// Gives document `doc` the terms `terms`, in place of those it had; a term given twice keeps its last weight.
    pub(crate) fn put(&mut self, doc: u32, terms: Vec<(String, f32)>) {
        self.remove(doc);
        for (term, weight) in &terms {
            self.postings.entry(term.clone()).or_default().insert(doc, *weight);
        }
        self.by_doc.insert(doc, terms);
    }

    /// Takes away the terms of document `doc`.
    pub(crate) fn remove(&mut self, doc: u32) {
        let Some(old) = self.by_doc.remove(&doc) else { return };
        for (term, _) in old {
            if let Some(list) = self.postings.get_mut(&term) {
                list.remove(&doc);
                if list.is_empty() {
                    self.postings.remove(&term);
                }
            }
        }
    }

    /// The terms of document `doc`.
    pub(crate) fn terms(&self, doc: u32) -> Option<&[(String, f32)]> {
        self.by_doc.get(&doc).map(Vec::as_slice)
    }

    /// The impacts of `term`, by document number.
    pub(crate) fn impacts(&self, term: &str) -> Option<&BTreeMap<u32, f32>> {
        self.postings.get(term)
    }

    /// The documents with terms, in their order.
    pub(crate) fn documents(&self) -> impl Iterator<Item = (u32, &[(String, f32)])> + '_ {
        self.by_doc.iter().map(|(d, t)| (*d, t.as_slice()))
    }

    /// The number of documents with terms.
    pub(crate) fn len(&self) -> usize {
        self.by_doc.len()
    }

    /// An estimate of its bytes: each term and weight, once by document and once in its posting list.
    pub(crate) fn memory_bytes(&self) -> usize {
        let terms: usize = self.by_doc.values().flatten().map(|(t, _)| 2 * (t.len() + 8)).sum();
        terms + 8 * self.by_doc.len()
    }
}
