//! The recall of a vector index (026 FR-098): for each query the share of the documents the exact
//! search finds that the approximate search finds too, both over the same segments, and the mean
//! of those shares. The queries are the vectors given, or a sample of the index's own vectors.

use std::collections::BTreeSet;

use teseladb_bson::{Document, Value};

use super::VectorIndexer;
use crate::query::search::SearchError;
use crate::query::vector_search::{QueryText, VectorQuery};

/// What a recall measures.
#[derive(Clone, Debug, PartialEq)]
pub struct RecallAsk {
    /// The path of the vectors.
    pub path: String,
    /// The documents each search gives.
    pub limit: usize,
    /// The candidates of the approximate search.
    pub num_candidates: usize,
}

/// The recall of each query and their mean; no mean without queries.
#[derive(Clone, Debug, PartialEq)]
pub struct Recall {
    /// The recall of each query, in their order.
    pub per_query: Vec<f64>,
    /// Their mean.
    pub mean: Option<f64>,
}

impl VectorIndexer {
    /// Up to `n` vectors of field `path` taken evenly from the documents in key order: the
    /// document's own for a `vector` field, its first passage's for an automatic embedding field.
    pub fn sample_vectors(&self, path: &str, n: usize) -> Vec<Vec<f32>> {
        let keys: Vec<&Vec<u8>> = self.segments.iter().flat_map(|s| s.docs.keys()).collect();
        let with: Vec<&[f32]> = keys.iter().filter_map(|k| self.vector(k, path)).collect();
        let take = n.min(with.len());
        (0..take).map(|i| with[i * with.len() / take].to_vec()).collect()
    }

    /// The recall of `queries` over field `ask.path`: each approximate search against the exact one
    /// over the same segments.
    ///
    /// # Errors
    ///
    /// The checks of `$vectorSearch`: the path is not a vector field of the index, a query has
    /// other dimensions, `limit` passes `numCandidates`.
    pub fn recall(&self, ask: &RecallAsk, queries: &[Vec<f32>]) -> Result<Recall, SearchError> {
        if !self.fields.iter().any(|f| f.path == ask.path) {
            return Err(SearchError(format!("{} is not indexed as vector", ask.path)));
        }
        let mut per_query = Vec::with_capacity(queries.len());
        for q in queries {
            let approximate = self.search(&self.query(ask, q, false)?)?;
            let exact = self.search(&self.query(ask, q, true)?)?;
            let wanted: BTreeSet<&Vec<u8>> = exact.iter().map(|f| &f.key).collect();
            let found = approximate.iter().filter(|f| wanted.contains(&f.key)).count();
            per_query.push(match wanted.len() {
                0 => 1.0,
                all => found as f64 / all as f64,
            });
        }
        let mean =
            (!per_query.is_empty()).then(|| per_query.iter().sum::<f64>() / per_query.len() as f64);
        Ok(Recall { per_query, mean })
    }

    /// The `$vectorSearch` of `vector` over `ask.path`, approximate or `exact`. Over an automatic
    /// embedding field the vector stands for a query text already embedded.
    fn query(
        &self,
        ask: &RecallAsk,
        vector: &[f32],
        exact: bool,
    ) -> Result<VectorQuery, SearchError> {
        let limit = i32::try_from(ask.limit).unwrap_or(i32::MAX);
        let mut spec = Document::new()
            .with("index", "")
            .with("path", ask.path.as_str())
            .with("queryVector", Value::Array(Vec::new()))
            .with("limit", limit);
        match exact {
            true => spec.push("exact", true),
            false => {
                spec.push("numCandidates", i32::try_from(ask.num_candidates).unwrap_or(i32::MAX))
            }
        }
        let mut q = VectorQuery::parse(&spec)?;
        q.vector = vector.to_vec();
        let auto = self.fields.iter().any(|f| f.path == ask.path && f.auto.is_some());
        if auto {
            q.text = Some(QueryText { text: String::new(), model: None });
        }
        Ok(q)
    }
}
