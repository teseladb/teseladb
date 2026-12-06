//! The search of a `vectorSearch` index: every segment's graph, or every vector with `exact`,
//! under the prefilter, the range and the nested root, grouped by document and given best first
//! with the order of equal scores the reference search server gives.

use teseladb_bson::{Document, RawDoc, Value};
use teseladb_mql::{Filter, MatchContext, NoExtensions};

use super::field::{Graph, Owner, space};
use super::nested::{compile, element_bytes};
use super::segment::{Segment, Stored};
use super::{VectorIndexer, in_range};
use crate::indexer::{Found, FoundPassage};
use crate::query::late_interaction;
use crate::query::search::SearchError;
use crate::query::vector_search::VectorQuery;
use crate::query::vector_search::passages::{Candidate, Grouped, group};
use crate::segment::hnsw::Rerank;
use crate::vector;

impl VectorIndexer {
    /// The documents `query` finds, best first (equal scores in key order), at most its
    /// `limit`.
    pub fn search(&self, query: &VectorQuery) -> Result<Vec<Found>, SearchError> {
        self.search_in(query, (&[], &[]), &|_| true)
    }

    /// [`VectorIndexer::search`] over the keys `[start, end)` of `span` only (an empty end has no
    /// bound), among the documents whose stored bytes `accept` takes: the search of one range of a
    /// SQL statement, whose prefilter is the statement's own (026 FR-053). The graphs skip what
    /// either leaves out as they skip what `filter` leaves out.
    pub fn search_in(
        &self,
        query: &VectorQuery,
        span: (&[u8], &[u8]),
        accept: &dyn Fn(&[u8]) -> bool,
    ) -> Result<Vec<Found>, SearchError> {
        self.search_reached(query, span, accept, &mut None)
    }

    /// [`VectorIndexer::search_in`], with the keys of every document among the candidates put in
    /// `reached` when it is given (026 FR-075).
    pub(super) fn search_reached(
        &self,
        query: &VectorQuery,
        (start, end): (&[u8], &[u8]),
        accept: &dyn Fn(&[u8]) -> bool,
        reached: &mut Option<std::collections::BTreeSet<Vec<u8>>>,
    ) -> Result<Vec<Found>, SearchError> {
        let (_, similarity, quantization) = query.check(&self.definition)?;
        let (similarity, quantization) = space(&similarity, quantization.as_deref());
        let filter = compile(query.filter.as_ref())?;
        let parent = compile(query.parent_filter.as_ref())?;
        let ctx = MatchContext { collation: None, ext: &NoExtensions, vars: None };
        let matches = |f: &Filter, bytes: &[u8]| {
            RawDoc::from_bytes(bytes).ok().is_some_and(|raw| f.matches(raw, &ctx).unwrap_or(false))
        };
        // Over nested elements `filter` reads the element: the document with its root replaced
        // by that element alone (026 FR-073).
        let field = self.fields.iter().find(|f| f.path == query.path);
        let nested = field.and_then(|f| f.nested.as_ref());
        // The second pass of 011 unless the query or the field declares its own (026 FR-092).
        let rerank = field.map_or(Rerank::defaults(quantization), |f| f.rerank(query));
        let mut found = Vec::new();
        let overlaps = |s: &Segment| {
            (end.is_empty() || s.start.as_slice() < end) && (s.end.is_empty() || start < &s.end[..])
        };
        for s in self.segments.iter().filter(|s| overlaps(s)) {
            let Some(graph) = s.graphs.iter().find(|g| g.path == query.path) else { continue };
            // A graph node is a passage of the document linked at its owner's node.
            let stored = |g: u32| {
                let owner = graph.owners.get(g as usize)?;
                let key = s.nodes.get(owner.node as usize)?.as_ref()?;
                s.docs.get(key).map(|d| (key, d))
            };
            let keep = |node: u32| {
                let Some((key, d)) = stored(node) else { return false };
                if !in_range(key, start, end) || !accept(&d.bytes) {
                    return false;
                }
                if parent.as_ref().is_some_and(|p| !matches(p, &d.bytes)) {
                    return false;
                }
                let Some(f) = &filter else { return true };
                match nested {
                    None => matches(f, &d.bytes),
                    Some((root, _)) => {
                        let ordinal = graph.owners.get(node as usize).map_or(0, |o| o.ordinal);
                        element_bytes(&d.doc, root, ordinal).is_some_and(|b| matches(f, &b))
                    }
                }
            };
            // Every candidate comes back, so that equal scores go in key order below whatever
            // order the nodes were linked in.
            let by_passage = nested.is_some()
                || self.fields.iter().any(|f| f.path == query.path && f.auto.is_some());
            let is_auto = self.fields.iter().any(|f| f.path == query.path && f.auto.is_some());
            let hits = match query.exact {
                true => {
                    vector::exact(graph.hnsw.vectors(), &query.vector, similarity, usize::MAX, keep)
                }
                false => candidates_by_document(graph, query, (by_passage, rerank), keep),
            };
            if let Some(reached) = reached.as_mut() {
                reached.extend(hits.iter().filter_map(|h| stored(h.doc)).map(|(k, _)| k.clone()));
            }
            let candidates: Vec<Candidate<&Vec<u8>, (Owner, &Stored)>> = hits
                .iter()
                .filter_map(|h| {
                    let (key, d) = stored(h.doc)?;
                    let owner = *graph.owners.get(h.doc as usize)?;
                    Some(Candidate { doc: key, score: h.score, passage: (owner, d) })
                })
                .collect();
            // `numCandidates` and `limit` count documents (026 FR-041).
            let documents = match query.exact {
                true => usize::MAX,
                false => query.num_candidates.max(query.limit),
            };
            let mut grouped = group(candidates, documents, query.score_mode);
            grouped.truncate(query.limit);
            for Grouped { doc: key, score, best: (owner, d) } in grouped {
                let passage = is_auto.then(|| FoundPassage {
                    path: query.path.clone(),
                    ordinal: owner.ordinal,
                    start: owner.start,
                    end: owner.end,
                });
                // With `returnStoredSource` the document is what the index keeps (026 FR-076).
                let doc = match query.return_stored_source {
                    true => self.definition.stored_source.project(&d.doc),
                    false => d.doc.clone(),
                };
                found.push(Found {
                    key: key.clone(),
                    score,
                    doc,
                    token: None,
                    details: None,
                    highlights: None,
                    passage,
                });
            }
        }
        found.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| id_order(&a.doc, &b.doc)));
        found.truncate(query.limit);
        Ok(found)
    }
}

impl VectorIndexer {
    /// The documents `keys` reranked by late interaction against the vectors `query` (026 FR-096, T346): the
    /// MaxSim of [`late_interaction`] over the vectors of each document's passages at `path`, best first, at most
    /// `limit`. A key without a vector at `path` is left out.
    pub fn late_interaction(
        &self,
        path: &str,
        query: &[Vec<f32>],
        keys: &[Vec<u8>],
        limit: usize,
    ) -> Vec<(Vec<u8>, f32)> {
        let wanted: std::collections::BTreeSet<&[u8]> = keys.iter().map(Vec::as_slice).collect();
        let mut passages: std::collections::BTreeMap<Vec<u8>, Vec<&[f32]>> = Default::default();
        let mut similarity = None;
        for s in &self.segments {
            let Some(graph) = s.graphs.iter().find(|g| g.path == path) else { continue };
            similarity.get_or_insert(graph.hnsw.similarity());
            for (node, owner) in graph.owners.iter().enumerate() {
                let Some(key) = s.nodes.get(owner.node as usize).and_then(Option::as_ref) else {
                    continue;
                };
                if !wanted.contains(key.as_slice()) || !s.docs.contains_key(key) {
                    continue;
                }
                if let Some(v) = graph.hnsw.vectors().get(node).and_then(Option::as_deref) {
                    passages.entry(key.clone()).or_default().push(v);
                }
            }
        }
        let Some(similarity) = similarity else { return Vec::new() };
        let candidates: Vec<(Vec<u8>, Vec<&[f32]>)> = passages.into_iter().collect();
        late_interaction::rerank(query, &candidates, similarity, limit)
    }
}

/// The candidate graph nodes of an approximate `query` over `graph`: `numCandidates` of them, or,
/// over the passages of an automatic embedding field, as many as give `numCandidates` documents,
/// doubling the passages asked for until they do or the graph has no more (026 FR-041).
fn candidates_by_document(
    graph: &Graph,
    query: &VectorQuery,
    (by_passage, rerank): (bool, Rerank),
    keep: impl Fn(u32) -> bool,
) -> Vec<vector::Scored> {
    let want = query.num_candidates.max(query.limit);
    let mut asked = want;
    loop {
        let hits = graph.hnsw.candidates_with(&query.vector, asked, &keep, rerank);
        if !by_passage || hits.len() < asked || asked >= graph.owners.len() {
            return hits;
        }
        let documents: std::collections::BTreeSet<u32> =
            hits.iter().filter_map(|h| graph.owners.get(h.doc as usize).map(|o| o.node)).collect();
        if documents.len() >= want {
            return hits;
        }
        asked = asked.saturating_mul(2).min(graph.owners.len());
    }
}

/// The order of two documents of equal score: by `_id`, the order the reference search server reads a collection
/// in when it builds the index (measured with `tests/compat/scenarios/vector-quantization.json`:
/// `_id` 1 before 8).
fn raw_id(bytes: &[u8]) -> Option<teseladb_bson::RawValue<'_>> {
    RawDoc::from_bytes(bytes).ok().and_then(|d| d.get("_id"))
}

fn id_order(a: &Document, b: &Document) -> std::cmp::Ordering {
    let bytes = |d: &Document| {
        Document::new().with("_id", d.get("_id").cloned().unwrap_or(Value::Null)).to_bytes().ok()
    };
    let (Some(x), Some(y)) = (bytes(a), bytes(b)) else { return std::cmp::Ordering::Equal };
    match (raw_id(&x), raw_id(&y)) {
        (Some(x), Some(y)) => teseladb_bson::compare(x, y, None),
        _ => std::cmp::Ordering::Equal,
    }
}
