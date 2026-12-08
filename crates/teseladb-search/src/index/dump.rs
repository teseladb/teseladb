//! A segment of a search index as an immutable file (011 FR-012): the documents of a
//! [`MemIndex`] written in the segment format (`segment-format.md`, [`crate::segment::file`]) with
//! the mark of the versions it applied, and read back without analyzing any text again.
//!
//! The deleted documents are left out and the live ones renumbered in their order, so a dump is
//! also the merge that drops deleted versions. Each text field keeps its postings (a term's
//! positions; a term twice at one position takes a second occurrence numbered by its offset), its
//! scoring lengths, and two reserved columns whose names hold a NUL, which no BSON field name can:
//! the number of tokens of each document with the field (stacked tokens included, the mean length
//! comes from them) and, in the first document, the field's query analyzer. The stored documents
//! go in `storedSource`'s table. The applied mark goes in the index name, `@physical.logical`.
//!
//! The vectors of the automatic embedding fields (026 FR-035) go in a `passages` section per field, a passage per
//! document with a vector until `chunking`, beside the field's vector section, and come back on load without
//! embedding again. The vector section is flat (no node linked, 026 FR-028): the index scores those fields with the
//! vectors it keeps.

use std::collections::BTreeMap;

use teseladb_bson::{Document, RawDoc};
use teseladb_keys::Hlc;
use teseladb_types::GroupId;

use super::table::TermTable;
use super::{MemIndex, TextField};
use crate::analysis::ANALYZERS_VERSION;
use crate::definition::Definition;
use crate::embed_source::PassageVector;
use crate::indexer::embedded_fields;
use crate::segment::Corrupt;
use crate::segment::data::{
    DocEntry, FieldData, Occurrence, Passage, PostingEntry, SegmentData, VectorData,
};
use crate::segment::file::{self, Segment};
use crate::segment::hnsw::GraphParams;
use crate::segment::passages::{is_held, write_held};
use crate::segment::postings;
use crate::vector_indexer::auto_space;

/// Prefix of the column with each document's number of tokens in a field.
const TOKENS: &str = "\0tokens\0";
/// Prefix of the column with a field's query analyzer.
const SEARCH: &str = "\0search\0";
/// Prefix of the column with each document's terms of an `autoEmbedSparse` field and their weights (026 FR-095).
const SPARSE: &str = "\0sparse\0";

/// Why a segment file cannot be served.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DumpError {
    /// The file is damaged or not a segment of a search index.
    Corrupt(&'static str),
    /// Other analyzers made its terms (FR-011): the segment is built again from the documents.
    Analyzers,
    /// The ranges of the files are not in key order, one after the other.
    Ranges,
}

impl From<Corrupt> for DumpError {
    fn from(c: Corrupt) -> DumpError {
        DumpError::Corrupt(c.0)
    }
}

/// The index name that carries `mark`.
pub(crate) fn mark_name(mark: Hlc) -> String {
    format!("@{}.{}", mark.physical, mark.logical)
}

/// The mark an index name written by [`mark_name`] carries.
fn parse_mark(name: &str) -> Option<Hlc> {
    let (physical, logical) = name.strip_prefix('@')?.split_once('.')?;
    Some(Hlc { physical: physical.parse().ok()?, logical: logical.parse().ok()? })
}

/// The mark the segment file `bytes` applied the versions up to.
pub fn applied_of(bytes: &[u8]) -> Result<Hlc, DumpError> {
    let seg = Segment::open(bytes)?;
    parse_mark(&seg.index).ok_or(DumpError::Corrupt("segment: applied mark"))
}

/// The occurrences of a term in one document from its positions (sorted, maybe repeated).
fn occurrences(positions: &[u32]) -> Vec<Occurrence> {
    let mut sorted = positions.to_vec();
    sorted.sort_unstable();
    let mut out: Vec<Occurrence> = Vec::with_capacity(sorted.len());
    for p in sorted {
        let start = match out.last() {
            Some(o) if o.position == p => o.start + 1,
            _ => 0,
        };
        out.push(Occurrence { position: p, start, end: 0 });
    }
    out
}

impl MemIndex {
    /// This index as a segment file covering the versions up to `mark`.
    pub fn dump(&self, mark: Hlc) -> Vec<u8> {
        self.dump_held(mark, &|_| false)
    }

    /// [`MemIndex::dump`] with the documents whose keys `held` takes marked as waiting for room under the tenant's
    /// `maxPassagesPerIndex` (026 FR-071).
    pub fn dump_held(&self, mark: Hlc, held: &dyn Fn(&[u8]) -> bool) -> Vec<u8> {
        let live: Vec<u32> = self.live().collect();
        let number: BTreeMap<u32, u32> =
            live.iter().enumerate().map(|(n, &id)| (id, n as u32)).collect();
        let mut data = SegmentData::new(GroupId(0), &mark_name(mark), ANALYZERS_VERSION);
        for &id in &live {
            let key = self.keys[id as usize].clone().unwrap_or_default();
            data.docs.push(DocEntry { key, ts: mark });
            let doc = self.docs[id as usize].as_ref().and_then(|d| d.to_bytes().ok());
            data.stored.push(doc);
        }
        for (path, f) in &self.fields {
            if f.lengths.is_empty() {
                continue;
            }
            let mut field = FieldData { lengths: vec![0; live.len()], ..FieldData::default() };
            let mut tokens = vec![None; live.len()];
            for (id, &len) in &f.lengths {
                let n = number[id] as usize;
                field.lengths[n] = len;
                let t = f.tokens.get(id).copied().unwrap_or(0);
                tokens[n] = Some(t.to_le_bytes().to_vec());
            }
            // The terms go sorted (FR-032).
            for (term, docs) in f.postings.sorted() {
                // The file numbers documents in key order, which is not the order they were
                // indexed in when a later key sorts first: its postings go by that number.
                let mut list: Vec<PostingEntry> = docs
                    .iter()
                    .map(|(id, ps)| PostingEntry {
                        doc: number[&id],
                        occurrences: occurrences(&ps.collect::<Vec<_>>()),
                    })
                    .collect();
                list.sort_unstable_by_key(|p| p.doc);
                field.terms.insert(term.as_bytes().to_vec(), list);
            }
            let mut search = vec![None; live.len()];
            search[0] = Some(f.search_analyzer.as_bytes().to_vec());
            data.fields.insert(path.clone(), field);
            data.columns.insert(format!("{TOKENS}{path}"), tokens);
            data.columns.insert(format!("{SEARCH}{path}"), search);
        }
        self.dump_embedded(&live, &mut data);
        for (path, field) in &self.sparse {
            let mut column = vec![None; live.len()];
            for (id, terms) in field.documents() {
                let Some(&n) = number.get(&id) else { continue };
                let mut bytes = Vec::new();
                postings::write_impacts(&mut bytes, terms);
                column[n as usize] = Some(bytes);
            }
            data.columns.insert(format!("{SPARSE}{path}"), column);
        }
        let marks: Vec<bool> = data.docs.iter().map(|d| held(&d.key)).collect();
        write_held(marks.into_iter(), &mut data);
        file::build(&data)
    }

    /// Puts in `data` the vectors of the automatic embedding fields of the documents `live` (in
    /// their order in the file) with their passages: each passage a row with its ordinal and
    /// offsets, one over the whole text without `chunking` (026 FR-023, FR-035, FR-041).
    fn dump_embedded(&self, live: &[u32], data: &mut SegmentData) {
        let mut auto = Vec::new();
        embedded_fields(&self.definition.mappings, "", &mut auto);
        for e in auto {
            let Some(by_doc) = self.embedded.get(&e.path) else { continue };
            let mut rows = Vec::new();
            let mut values = Vec::new();
            for (n, id) in live.iter().enumerate() {
                let Some(passages) = by_doc.get(id) else { continue };
                for p in passages {
                    let (ordinal, start, end) = (p.ordinal, p.start, p.end);
                    rows.push(Passage { doc: n as u32, ordinal, start, end });
                    values.push(Some(p.vector.clone()));
                }
            }
            if rows.is_empty() {
                continue;
            }
            let (similarity, quantization) = auto_space(&e.field);
            let vectors = VectorData { dims: e.dims, similarity, quantization, values };
            data.vectors.insert(e.path.clone(), vectors);
            // The index scores them with the vectors it keeps: a graph over them would hold the core while it is
            // linked, and nobody reads it (026 FR-028).
            data.graphs
                .insert(e.path.clone(), GraphParams { flat: true, ..GraphParams::default() });
            data.passages.insert(e.path, rows);
        }
    }

    /// Takes the vectors of the automatic embedding fields that `data` holds by passage, each
    /// passage with its ordinal and offsets, in the order the file keeps them.
    fn load_embedded(&mut self, data: &SegmentData) -> Result<(), DumpError> {
        for (path, rows) in &data.passages {
            let v = data.vectors.get(path).ok_or(DumpError::Corrupt("segment: passages"))?;
            for (row, vector) in rows.iter().zip(&v.values) {
                let Some(vector) = vector else { continue };
                let (ordinal, start, end) = (row.ordinal, row.start, row.end);
                let passage = PassageVector { ordinal, start, end, vector: vector.clone() };
                let by_doc = self.embedded.entry(path.clone()).or_default();
                by_doc.entry(row.doc).or_default().push(passage);
            }
        }
        Ok(())
    }

    /// The index of `definition` a segment file written by [`MemIndex::dump`] holds.
    pub fn load(definition: Definition, bytes: &[u8]) -> Result<MemIndex, DumpError> {
        Self::load_held(definition, bytes).map(|(index, _)| index)
    }

    /// [`MemIndex::load`] with the keys of the documents the file marks as waiting for room (026 FR-071).
    pub fn load_held(
        definition: Definition,
        bytes: &[u8],
    ) -> Result<(MemIndex, Vec<Vec<u8>>), DumpError> {
        let seg = Segment::open(bytes)?;
        if seg.analyzer_version != ANALYZERS_VERSION {
            return Err(DumpError::Analyzers);
        }
        let data = seg.to_data()?;
        parse_mark(&data.index).ok_or(DumpError::Corrupt("segment: applied mark"))?;
        let mut index = MemIndex::new(definition);
        for (id, (entry, stored)) in data.docs.iter().zip(&data.stored).enumerate() {
            let bytes = stored.as_deref().ok_or(DumpError::Corrupt("segment: stored document"))?;
            let raw = RawDoc::from_bytes(bytes)
                .map_err(|_| DumpError::Corrupt("segment: stored document"))?;
            index.keys.push(Some(entry.key.clone()));
            let doc = Document::from(raw);
            index.doc_bytes += doc.encoded_len();
            index.docs.push(Some(std::sync::Arc::new(doc)));
            index.by_key.insert(entry.key.clone(), id as u32);
        }
        for (path, field) in &data.fields {
            let column = |prefix: &str| {
                data.columns
                    .get(&format!("{prefix}{path}"))
                    .ok_or(DumpError::Corrupt("segment: field columns"))
            };
            let (tokens, search) = (column(TOKENS)?, column(SEARCH)?);
            let analyzer = search.first().cloned().flatten().unwrap_or_default();
            let mut f = TextField {
                search_analyzer: String::from_utf8(analyzer)
                    .map_err(|_| DumpError::Corrupt("segment: query analyzer"))?,
                similarity: index.similarity_of(path),
                ..TextField::default()
            };
            for (id, t) in tokens.iter().enumerate() {
                let Some(t) = t else { continue };
                let t: [u8; 4] =
                    t.as_slice().try_into().map_err(|_| DumpError::Corrupt("segment: tokens"))?;
                f.lengths.insert(id as u32, field.lengths[id]);
                f.tokens.insert(id as u32, u32::from_le_bytes(t));
            }
            let mut lists: Vec<(String, Vec<(u32, Vec<u32>)>)> = Vec::new();
            for (term, list) in &field.terms {
                let term = String::from_utf8(term.clone())
                    .map_err(|_| DumpError::Corrupt("segment: term"))?;
                let docs: BTreeMap<u32, Vec<u32>> = list
                    .iter()
                    .map(|p| (p.doc, p.occurrences.iter().map(|o| o.position).collect()))
                    .collect();
                lists.push((term, docs.into_iter().collect()));
            }
            for (id, positions) in lists.iter().flat_map(|(_, d)| d.iter()) {
                let end = positions.iter().max().map_or(0, |p| p + 1);
                let e = f.ends.entry(*id).or_insert(0);
                *e = (*e).max(end);
            }
            f.postings = TermTable::from_lists(lists);
            index.fields.insert(path.clone(), f);
        }
        index.load_embedded(&data)?;
        for (name, column) in &data.columns {
            let Some(path) = name.strip_prefix(SPARSE) else { continue };
            for (id, bytes) in column.iter().enumerate() {
                let Some(bytes) = bytes else { continue };
                let terms = postings::read_impacts(bytes)?;
                index.sparse.entry(path.to_owned()).or_default().put(id as u32, terms);
            }
        }
        let held = (data.docs.iter().enumerate())
            .filter(|(n, _)| is_held(&data, *n))
            .map(|(_, d)| d.key.clone())
            .collect();
        Ok((index, held))
    }
}
