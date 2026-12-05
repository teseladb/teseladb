//! The searches of the search functions of a statement (026 FR-054, FR-055): `vector_search()` runs `$vectorSearch`,
//! `text_search()` the first k of `$search`, and `hybrid_search()` fuses both as `$rankFusion` and `$scoreFusion` do
//! (`teseladb_exec::pipeline::fusion`), on the node's indexes, through the same code as those stages.

use std::cmp::Ordering;
use std::sync::Arc;

use teseladb_bson::{Document, RawDoc, Value};
use teseladb_exec::pipeline::search::Scored;
use teseladb_meta::catalog::Namespace;
use teseladb_search::query::vector_search::passages;
use teseladb_sql::catalog::TableName;
use teseladb_sql::table_search::{
    Fusion, ID_COLUMN, PASSAGE_COLUMNS, SCORE_COLUMN, SearchCall, SearchFunction, SearchQuery,
    TableSearcher,
};
use teseladb_sqlexec::error::CodedError;
use teseladb_sqlplan::common::{Result as PlanResult, SqlError};

use super::super::search_ops;
use super::super::{Backend, Shared};
use super::may_find;
use crate::error::{CommandError, UNAUTHORIZED};

/// The `$meta` name of the score of `$vectorSearch`.
const VECTOR_SEARCH_SCORE: &str = "vectorSearchScore";
/// The `$meta` name of the score of `$search`.
const SEARCH_SCORE: &str = "searchScore";
/// The rank constant of reciprocal rank fusion, `$rankFusion`'s.
const RANK_CONSTANT: f64 = 60.0;

/// The node's searcher of a statement: its own backend, which reads at the statement's mark, and the node's state.
pub struct SqlSearch<B> {
    backend: B,
    shared: Arc<Shared>,
}

impl<B> std::fmt::Debug for SqlSearch<B> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqlSearch").finish_non_exhaustive()
    }
}

impl<B: Backend> SqlSearch<B> {
    /// The searcher over `backend`, made for the statement's thread, with the node's state `shared`.
    pub fn new(backend: B, shared: Arc<Shared>) -> Self {
        Self { backend, shared }
    }

    /// The `$vectorSearch` of `call` with `index`, giving `limit` documents.
    fn vector_spec(
        &mut self,
        ns: &Namespace,
        call: &SearchCall,
        limit: usize,
    ) -> Result<Document, CommandError> {
        let text = matches!(call.query, SearchQuery::Text(_));
        let path = search_ops::vector_path(&mut self.backend, ns, &call.index, text)?;
        let whole = |n: usize| i64::try_from(n).unwrap_or(i64::MAX);
        let mut spec = Document::new()
            .with("index", call.index.clone())
            .with("path", path)
            .with("limit", whole(limit));
        spec = match &call.query {
            SearchQuery::Vector(v) => {
                let components = v.iter().map(|x| Value::Double(f64::from(*x))).collect();
                spec.with("queryVector", Value::Array(components))
            }
            SearchQuery::Text(t) => spec.with("query", Document::new().with("text", t.clone())),
        };
        spec = match call.exact {
            true => spec.with("exact", true),
            false => spec.with("numCandidates", whole(call.candidates().max(limit))),
        };
        if let Some(filter) = &call.filter {
            spec = spec.with("filter", filter.clone());
        }
        Ok(spec)
    }

    /// What `$vectorSearch` finds for `call`, at most `limit`.
    fn vector(
        &mut self,
        ns: &Namespace,
        call: &SearchCall,
        limit: usize,
    ) -> Result<Vec<Scored>, CommandError> {
        let spec = self.vector_spec(ns, call, limit)?;
        search_ops::source(&mut self.backend, &self.shared, ns, "$vectorSearch", &spec)
    }

    /// The first `limit` that `$search` finds with index `index` for the text of `call` in any field.
    fn text(
        &mut self,
        ns: &Namespace,
        call: &SearchCall,
        index: &str,
        limit: usize,
    ) -> Result<Vec<Scored>, CommandError> {
        let SearchQuery::Text(query) = &call.query else { return Ok(Vec::new()) };
        let every = Document::new().with("wildcard", "*");
        let text = Document::new().with("query", query.clone()).with("path", every);
        let spec = Document::new().with("index", index).with("text", text);
        let stage = ("$search", &spec);
        let mut ranked =
            search_ops::ranked(&mut self.backend, &self.shared, ns, stage, Some(limit))?;
        let n = ranked.metas.len().min(limit);
        let docs = search_ops::documents(&mut self.backend, &self.shared, &mut ranked, 0, n)?;
        let metas = ranked.metas.into_iter().take(n);
        Ok(docs.into_iter().zip(metas).map(|(doc, meta)| Scored { doc, meta }).collect())
    }

    fn run(&mut self, database: &str, call: &SearchCall) -> Result<Vec<Document>, CommandError> {
        let ns = Namespace { db: database.to_owned(), coll: call.table.clone() };
        Ok(match call.function {
            SearchFunction::Vector => rows(self.vector(&ns, call, call.k)?, VECTOR_SEARCH_SCORE),
            SearchFunction::Text => rows(self.text(&ns, call, &call.index, call.k)?, SEARCH_SCORE),
            SearchFunction::Hybrid => {
                let by_vector = self.vector(&ns, call, call.k)?;
                let text_index = call.text_index.clone().unwrap_or_default();
                let by_text = self.text(&ns, call, &text_index, call.k)?;
                let fused =
                    fuse(&[(by_vector, VECTOR_SEARCH_SCORE), (by_text, SEARCH_SCORE)], call.fusion);
                fused.into_iter().take(call.k).collect()
            }
        })
    }
}

impl<B: Backend> TableSearcher for SqlSearch<B> {
    fn search(&mut self, database: &str, call: &SearchCall) -> PlanResult<Vec<Document>> {
        self.run(database, call).map_err(|e| sql_error(&e))
    }

    fn read_at(&mut self, (physical, logical): (u64, u32)) {
        let at = teseladb_hlc::Hlc { physical, logical };
        let mark = teseladb_txn::causal::ReadMark { at, learned: false, uncertain_to: None };
        self.backend.set_read_mark(Some(mark));
    }
}

/// A searcher that runs a search only on a table the statement's user may read (`find`, 025 FR-024).
pub struct Authorized {
    /// The node's searcher.
    pub inner: Box<dyn TableSearcher>,
    /// The user's privileges; `None` without authorization.
    pub privileges: Option<Vec<teseladb_auth::privileges::Privilege>>,
}

impl TableSearcher for Authorized {
    fn search(&mut self, database: &str, call: &SearchCall) -> PlanResult<Vec<Document>> {
        let table = TableName::new(database, call.table.as_str());
        if !may_find(self.privileges.as_deref(), &table) {
            let message = format!("not authorized on {database} to execute command {{ sql: ... }}");
            return Err(sql_error(&CommandError::new(UNAUTHORIZED, message)));
        }
        self.inner.search(database, call)
    }

    fn read_at(&mut self, mark: (u64, u32)) {
        self.inner.read_at(mark);
    }
}

/// `error` as the statement fails with it, its code kept.
fn sql_error(error: &CommandError) -> SqlError {
    SqlError::External(Box::new(CodedError {
        code: error.code.code,
        name: error.code.name,
        message: error.errmsg.clone(),
        retryable: false,
    }))
}

/// The rows of `found`: each document's `_id` and its score, the metadata `meta`, and the columns of its best
/// passage when the search gave one (026 FR-041); a column a row lacks reads as `NULL`.
fn rows(found: Vec<Scored>, meta: &str) -> Vec<Document> {
    found
        .into_iter()
        .map(|s| {
            let id = s.doc.get(ID_COLUMN).cloned().unwrap_or(Value::Null);
            let score = s.meta.get(meta).cloned().unwrap_or(Value::Null);
            let row = Document::new().with(ID_COLUMN, id).with(SCORE_COLUMN, score);
            match s.meta.get(passages::VECTOR_SEARCH_PASSAGE) {
                Some(Value::Document(p)) => with_passage(row, p),
                _ => row,
            }
        })
        .collect()
}

/// `row` with the passage columns of the passage metadata `p`: its offsets as `Int64`, its text as it is.
fn with_passage(mut row: Document, p: &Document) -> Document {
    let [ordinal, start, end, text] = PASSAGE_COLUMNS;
    let whole = |v: Option<&Value>| match v {
        Some(Value::Int32(n)) => Value::Int64(i64::from(*n)),
        Some(Value::Int64(n)) => Value::Int64(*n),
        _ => Value::Null,
    };
    row.push(ordinal, whole(p.get(passages::PASSAGE_ORDINAL)));
    row.push(start, whole(p.get(passages::PASSAGE_START)));
    row.push(end, whole(p.get(passages::PASSAGE_END)));
    row.push(text, p.get(passages::PASSAGE_TEXT).cloned().unwrap_or(Value::Null));
    row
}

/// The score of `s`, its metadata `meta`, as a number.
fn score_of(s: &Scored, meta: &str) -> f64 {
    match s.meta.get(meta) {
        Some(Value::Double(x)) => *x,
        Some(Value::Int32(x)) => f64::from(*x),
        _ => 0.0,
    }
}

/// The order of two `_id` values, as BSON compares them.
fn id_order(a: &Value, b: &Value) -> Ordering {
    let bytes = |v: &Value| Document::new().with(ID_COLUMN, v.clone()).to_bytes().ok();
    match (bytes(a), bytes(b)) {
        (Some(x), Some(y)) => match (RawDoc::from_bytes(&x), RawDoc::from_bytes(&y)) {
            (Ok(x), Ok(y)) => teseladb_bson::compare_docs(x, y, None),
            _ => Ordering::Equal,
        },
        _ => Ordering::Equal,
    }
}

/// The documents of `lists`, each list of a search with the metadata of its score, fused as `$rankFusion` (`Rank`,
/// the sum of `1 / (60 + rank)` over the lists that hold a document, ranks from 1) or `$scoreFusion` with
/// `minMaxScaler` (`Score`, the scores of each list scaled to [0, 1] and averaged over all the lists): each document
/// once, the highest first, equal scores by `_id`; rows of `_id` and `score`.
fn fuse(lists: &[(Vec<Scored>, &str)], fusion: Fusion) -> Vec<Document> {
    let mut found: Vec<(Value, Vec<Option<f64>>)> = Vec::new();
    for (i, (list, meta)) in lists.iter().enumerate() {
        let raw: Vec<f64> = list.iter().map(|s| score_of(s, meta)).collect();
        let (lo, hi) = raw
            .iter()
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), x| (lo.min(*x), hi.max(*x)));
        for (rank, (s, raw)) in list.iter().zip(&raw).enumerate() {
            let value = match fusion {
                Fusion::Rank => (rank + 1) as f64,
                Fusion::Score if hi > lo => (raw - lo) / (hi - lo),
                Fusion::Score => 0.0,
            };
            let id = s.doc.get(ID_COLUMN).cloned().unwrap_or(Value::Null);
            let at = match found.iter().position(|(known, _)| *known == id) {
                Some(at) => at,
                None => {
                    found.push((id, vec![None; lists.len()]));
                    found.len() - 1
                }
            };
            found[at].1[i].get_or_insert(value);
        }
    }
    let mut scored: Vec<(f64, Value)> = found
        .into_iter()
        .map(|(id, per)| {
            let present = per.iter().flatten();
            let value = match fusion {
                Fusion::Rank => present.map(|rank| 1.0 / (RANK_CONSTANT + rank)).sum(),
                Fusion::Score => present.sum::<f64>() / lists.len() as f64,
            };
            (value, id)
        })
        .collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| id_order(&a.1, &b.1)));
    scored
        .into_iter()
        .map(|(score, id)| Document::new().with(ID_COLUMN, id).with(SCORE_COLUMN, score))
        .collect()
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn list(ids: &[i32], meta: &str, scores: &[f64]) -> Vec<Scored> {
        ids.iter()
            .zip(scores)
            .map(|(id, score)| Scored {
                doc: Document::new().with(ID_COLUMN, *id),
                meta: BTreeMap::from([(meta.to_owned(), Value::Double(*score))]),
            })
            .collect()
    }

    fn fused(rows: &[Document]) -> Vec<(i32, f64)> {
        rows.iter()
            .map(|d| match (d.get(ID_COLUMN), d.get(SCORE_COLUMN)) {
                (Some(Value::Int32(id)), Some(Value::Double(s))) => (*id, *s),
                other => panic!("{other:?}"),
            })
            .collect()
    }

    /// `$rankFusion`'s sum of `1 / (60 + rank)`: a document both lists hold comes first, then the others by their
    /// rank, equal scores by `_id`.
    #[test]
    fn rank_fusion_adds_the_reciprocal_ranks() {
        let vector = list(&[1, 2, 3], "v", &[0.9, 0.8, 0.7]);
        let text = list(&[3, 4], "t", &[5.0, 1.0]);
        let rows = fused(&fuse(&[(vector, "v"), (text, "t")], Fusion::Rank));
        let ids: Vec<i32> = rows.iter().map(|(id, _)| *id).collect();
        assert_eq!(ids, [3, 1, 2, 4]);
        let both = 1.0 / 63.0 + 1.0 / 61.0;
        assert!((rows[0].1 - both).abs() < 1e-12);
        assert!((rows[1].1 - 1.0 / 61.0).abs() < 1e-12);
        assert!((rows[2].1 - 1.0 / 62.0).abs() < 1e-12, "2 before 4: equal scores by _id");
        assert!((rows[3].1 - 1.0 / 62.0).abs() < 1e-12);
    }

    /// `$scoreFusion` with `minMaxScaler`: each list's scores scaled to [0, 1] and averaged over both lists.
    #[test]
    fn score_fusion_averages_the_scaled_scores() {
        let vector = list(&[1, 2], "v", &[0.9, 0.5]);
        let text = list(&[2, 3], "t", &[4.0, 2.0]);
        let rows = fused(&fuse(&[(vector, "v"), (text, "t")], Fusion::Score));
        assert_eq!(rows, [(1, 0.5), (2, 0.5), (3, 0.0)]);
        // One score alone scales to 0.
        let rows = fused(&fuse(&[(list(&[7], "v", &[3.0]), "v")], Fusion::Score));
        assert_eq!(rows, [(7, 0.0)]);
    }

    #[test]
    fn the_rows_of_a_search_are_the_id_and_the_score_of_its_stage() {
        let rows = rows(list(&[5, 6], "vectorSearchScore", &[0.75, 0.5]), VECTOR_SEARCH_SCORE);
        assert_eq!(fused(&rows), [(5, 0.75), (6, 0.5)]);
    }

    /// 026 FR-041: the passage columns of `vector_search()` carry the best passage of each document, and stay out
    /// of a row whose document has none.
    #[test]
    fn the_rows_of_a_vector_search_carry_the_best_passage() {
        let mut found = list(&[5, 6], "vectorSearchScore", &[0.75, 0.5]);
        let passage = Document::new()
            .with("ordinal", 2)
            .with("start", 10)
            .with("end", 15)
            .with("text", "perro");
        found[0].meta.insert("vectorSearchPassage".to_owned(), Value::Document(passage));
        let rows = rows(found, VECTOR_SEARCH_SCORE);
        let [ordinal, start, end, text] = teseladb_sql::table_search::PASSAGE_COLUMNS;
        let want = Document::new()
            .with(ID_COLUMN, 5)
            .with(SCORE_COLUMN, 0.75)
            .with(ordinal, Value::Int64(2))
            .with(start, Value::Int64(10))
            .with(end, Value::Int64(15))
            .with(text, "perro");
        assert_eq!(rows[0], want);
        assert_eq!(rows[1], Document::new().with(ID_COLUMN, 6).with(SCORE_COLUMN, 0.5));
    }
}
