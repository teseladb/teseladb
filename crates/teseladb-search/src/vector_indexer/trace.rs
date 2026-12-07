//! The trace of the documents `explainOptions.traceDocumentIds` names (026 FR-075): for each
//! `_id`, whether the search reached it among its candidates, its score against the query, whether
//! it came back and at which rank, and otherwise why not.

use std::collections::BTreeSet;

use teseladb_bson::{Document, RawDoc, Value};
use teseladb_mql::{Filter, FilterUse, MatchContext, NoExtensions};

use super::{VectorIndexer, space};
use crate::query::search::SearchError;
use crate::query::vector_search::{
    DROP_FILTER, DROP_LIMIT, DROP_NO_VECTOR, DROP_NOT_CANDIDATE, DROP_NOT_FOUND, VectorQuery,
};

/// Whether the document of `bytes` passes the prefilter of `query` and its `parentFilter` (none
/// passes all).
fn passes(query: &VectorQuery, bytes: &[u8]) -> Result<bool, SearchError> {
    for f in [&query.filter, &query.parent_filter].into_iter().flatten() {
        if !matches(f, bytes)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Whether the document of `bytes` matches filter `f`.
fn matches(f: &Document, bytes: &[u8]) -> Result<bool, SearchError> {
    let filter_bytes = f.to_bytes().map_err(|e| SearchError(format!("{e:?}")))?;
    let raw = RawDoc::from_bytes(&filter_bytes).map_err(|e| SearchError(format!("{e:?}")))?;
    let filter = Filter::parse(raw, FilterUse::Query).map_err(|e| SearchError(e.message))?;
    let ctx = MatchContext { collation: None, ext: &NoExtensions, vars: None };
    let doc = RawDoc::from_bytes(bytes).map_err(|e| SearchError(format!("{e:?}")))?;
    Ok(filter.matches(doc, &ctx).unwrap_or(false))
}

impl VectorIndexer {
    /// The trace of each `_id` of `query.trace_ids`, in their order; none without them. Each is
    /// `{documentId, visited, returned}`, with `rank` (from 1) when it came back,
    /// `vectorSearchScore` when it has a vector at the query's path (its best passage's), and
    /// `dropReason` when it did not come back: `NOT_FOUND`, `NO_VECTOR`, `FILTER`,
    /// `NOT_CANDIDATE` or `LIMIT`.
    pub fn trace(&self, query: &VectorQuery) -> Result<Vec<Document>, SearchError> {
        if query.trace_ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut reached = Some(BTreeSet::new());
        let found = self.search_reached(query, (&[], &[]), &|_| true, &mut reached)?;
        let reached = reached.unwrap_or_default();
        let (_, similarity, quantization) = query.check(&self.definition)?;
        let (similarity, _) = space(&similarity, quantization.as_deref());
        let mut out = Vec::with_capacity(query.trace_ids.len());
        for id in &query.trace_ids {
            let mut t = Document::new().with("documentId", id.clone());
            let held = self
                .segments
                .iter()
                .find_map(|s| s.docs.iter().find(|(_, d)| d.doc.get("_id") == Some(id)));
            let Some((key, stored)) = held else {
                out.push(dropped(t, false, DROP_NOT_FOUND));
                continue;
            };
            let mut vectors = self.passages(key, &query.path);
            if vectors.is_empty() {
                let own = self.vector(key, &query.path).map(<[f32]>::to_vec);
                vectors.extend(own.map(|vector| super::PassageVector {
                    ordinal: 0,
                    start: 0,
                    end: 0,
                    vector,
                }));
            }
            let score = vectors
                .iter()
                .filter(|p| p.vector.len() == query.vector.len())
                .map(|p| similarity.score(&p.vector, &query.vector))
                .reduce(f32::max);
            let visited = reached.contains(key);
            let Some(score) = score else {
                out.push(dropped(t, visited, DROP_NO_VECTOR));
                continue;
            };
            t.push("vectorSearchScore", Value::Double(f64::from(score)));
            if !passes(query, &stored.bytes)? {
                out.push(dropped(t, visited, DROP_FILTER));
                continue;
            }
            // The reference's fields (026 T203, the reference search server 1.70.6): a returned document carries no `dropReason`.
            match found.iter().position(|f| &f.key == key) {
                Some(_) => {
                    t.push("visited", true);
                    out.push(t);
                }
                None if visited => out.push(dropped(t, true, DROP_LIMIT)),
                None => out.push(dropped(t, false, DROP_NOT_CANDIDATE)),
            }
        }
        Ok(out)
    }
}

/// `t` of a document that did not come back, for `reason`.
fn dropped(mut t: Document, visited: bool, reason: &str) -> Document {
    t.push("visited", visited);
    t.push("dropReason", reason);
    t
}
