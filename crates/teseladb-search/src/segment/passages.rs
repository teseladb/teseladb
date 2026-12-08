//! The passages of a segment (026 FR-023, FR-035, `segment-format.md` of 011): each automatic
//! embedding field keeps a row per passage (document, ordinal, start and end offsets), and its
//! vectors are by passage, in the order of the rows. A version 1 segment has no `passages` section
//! and reads with one passage per document with a vector, without offsets.
//!
//! A passage has no key of its own: deleting or replacing its document's version deletes it, a
//! merge keeps it with its document, and a split gives it to the half its document goes to.

use std::collections::BTreeMap;

use teseladb_keys::Hlc;

use crate::segment::data::{FieldData, Passage, SegmentData, VectorData};

/// The passages of field `path` of `data` with their vectors: its `passages` section, or, in a
/// segment without one, a passage for each document with a vector, as a version 1 segment reads.
/// Empty when the field has no vectors.
pub fn rows_of<'a>(data: &'a SegmentData, path: &str) -> Vec<(Passage, &'a Option<Vec<f32>>)> {
    let Some(v) = data.vectors.get(path) else { return Vec::new() };
    match data.passages.get(path) {
        Some(rows) => rows.iter().copied().zip(&v.values).collect(),
        None => whole_documents(&v.values).map(|p| (p, &v.values[p.doc as usize])).collect(),
    }
}

/// A passage of ordinal 0 for each document whose slot has a vector, in document order.
pub(crate) fn whole_documents(values: &[Option<Vec<f32>>]) -> impl Iterator<Item = Passage> + '_ {
    (0..)
        .zip(values)
        .filter(|(_, v)| v.is_some())
        .map(|(doc, _)| Passage { doc, ..Passage::default() })
}

/// The column that marks the documents whose passages the tenant's `maxPassagesPerIndex` left out of the index (026
/// FR-071), which wait to be embedded again. Its name holds a NUL, which no BSON field name can, like the reserved
/// columns of [`crate::index`]'s files; a split keeps it with the other columns.
const HELD_COLUMN: &str = "\0held\0";

/// The mark of a document that waits.
const HELD_MARK: [u8; 1] = [1];

/// Writes the marks `held`, one per document in the order of `data.docs`, as the column of the documents that wait;
/// none when no document waits, so that the file reads as one written before the column.
pub(crate) fn write_held(held: impl Iterator<Item = bool>, data: &mut SegmentData) {
    let column: Vec<Option<Vec<u8>>> = held.map(|h| h.then(|| HELD_MARK.to_vec())).collect();
    if column.iter().any(Option::is_some) {
        data.columns.insert(HELD_COLUMN.to_owned(), column);
    }
}

/// Whether document `n` of `data` waits.
pub(crate) fn is_held(data: &SegmentData, n: usize) -> bool {
    data.columns.get(HELD_COLUMN).and_then(|c| c.get(n)).is_some_and(Option::is_some)
}

/// The passages of `rows` whose document is live at `at`: not deleted, or deleted after `at`,
/// in the deletion map `deletes` of their segment.
pub fn live(rows: &[Passage], deletes: &BTreeMap<u32, Hlc>, at: Hlc) -> Vec<Passage> {
    rows.iter().copied().filter(|p| deletes.get(&p.doc).is_none_or(|ts| *ts > at)).collect()
}

/// `data` cut at key `at`: the documents below it, then those at or above it, each half with its
/// documents' terms, columns, cells, stored fields, vectors and passages, numbered again from 0.
/// Neither half embeds anything: the vectors go with their passages.
pub fn split(data: &SegmentData, at: &[u8]) -> (SegmentData, SegmentData) {
    let cut = data.docs.partition_point(|d| d.key.as_slice() < at);
    (part(data, 0..cut), part(data, cut..data.docs.len()))
}

/// The documents `docs` of `data` as a segment of their own.
fn part(data: &SegmentData, docs: std::ops::Range<usize>) -> SegmentData {
    let mut out = SegmentData::new(data.range, &data.index, data.analyzer_version);
    out.graphs = data.graphs.clone();
    out.candidate_dims = data.candidate_dims.clone();
    out.applied_index = data.applied_index;
    let base = docs.start as u32;
    let inside = |doc: u32| docs.contains(&(doc as usize));
    out.docs = data.docs[docs.clone()].to_vec();
    out.stored = data.stored[docs.clone()].to_vec();
    for (name, field) in &data.fields {
        let mut terms = BTreeMap::new();
        for (term, list) in &field.terms {
            let kept: Vec<_> = list
                .iter()
                .filter(|p| inside(p.doc))
                .map(|p| {
                    let mut p = p.clone();
                    p.doc -= base;
                    p
                })
                .collect();
            if !kept.is_empty() {
                terms.insert(term.clone(), kept);
            }
        }
        let lengths = field.lengths[docs.clone()].to_vec();
        out.fields.insert(name.clone(), FieldData { lengths, terms });
    }
    for (name, col) in &data.columns {
        out.columns.insert(name.clone(), col[docs.clone()].to_vec());
    }
    for (name, cells) in &data.geo {
        out.geo.insert(name.clone(), cells[docs.clone()].to_vec());
    }
    for (name, v) in &data.vectors {
        let values = match data.passages.get(name) {
            None => v.values[docs.clone()].to_vec(),
            Some(rows) => {
                let mut kept = Vec::new();
                let mut values = Vec::new();
                for (row, vector) in rows.iter().zip(&v.values).filter(|(r, _)| inside(r.doc)) {
                    kept.push(Passage { doc: row.doc - base, ..*row });
                    values.push(vector.clone());
                }
                out.passages.insert(name.clone(), kept);
                values
            }
        };
        let (dims, similarity, quantization) = (v.dims, v.similarity, v.quantization);
        out.vectors.insert(name.clone(), VectorData { dims, similarity, quantization, values });
    }
    out
}
