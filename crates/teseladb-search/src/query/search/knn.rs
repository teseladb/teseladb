//! The `vectorSearch` operator of `$search` (011 FR-002, FR-005) over a `vector` field of a `search` index, or an
//! automatic embedding field: the `limit` nearest documents, exactly, among those its `filter` operator selects,
//! scored with the field's similarity as `$vectorSearch` scores it (`1 / (1 + d²)` for `euclidean`,
//! `(1 + x) / 2` for `cosine` and `dotProduct`), as the reference search server 1.70.6 ran the same search through
//! its obsolete `knnBeta` (measured 02-11-2026, `scratchpad/lane3j/m3.js`). `knnBeta` itself and the `knnVector`
//! type do not exist here (DV-014).

use std::collections::BTreeMap;

use teseladb_bson::{Document, Value};

use super::{Operator, Score, SearchError, parse_root, parse_score, shape, value_at};
use crate::definition::{AutoEmbedForm, FieldMapping, Quantization, SIMILARITIES};
use crate::embed_source::PassageVector;
use crate::index::MemIndex;
use crate::indexer::FoundPassage;
use crate::query::vector_search::{
    EXACTLY_ONE, QueryText, not_auto_embed, not_embedded, read_query_text,
};

/// The largest `limit`.
const MAX_K: i64 = i32::MAX as i64;

/// A `vectorSearch` operator.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Knn {
    path: String,
    /// The query vector; empty for a query text not embedded yet.
    vector: Vec<f64>,
    /// `query` with text of the `vectorSearch` operator, over an automatic embedding field (026
    /// FR-038), for the coordinator to embed (FR-039).
    text: Option<QueryText>,
    pub(super) k: usize,
    filter: Option<Box<Operator>>,
    pub(super) score: Score,
    /// The last of the `k` nearest documents of every segment of the index, when the index has several (F011):
    /// the operator keeps the documents of its segment that come before it or are it, and not its segment's `k`.
    pub(super) cut: Option<Cut>,
}

/// A document of a `vectorSearch` operator's ranking over every segment of an index: its similarity
/// and its key. The ranking is by similarity, best first, and by key between equal ones.
#[derive(Clone, Debug, PartialEq)]
pub struct Cut {
    pub(super) score: f32,
    pub(super) key: Vec<u8>,
}

impl Cut {
    /// Whether the document of `key` with similarity `score` ranks before this one or is it.
    fn admits(&self, score: f32, key: &[u8]) -> bool {
        match score.total_cmp(&self.score) {
            std::cmp::Ordering::Greater => true,
            std::cmp::Ordering::Equal => key <= self.key.as_slice(),
            std::cmp::Ordering::Less => false,
        }
    }

    /// The ranking of two documents: `a` first gives `Less`.
    pub(super) fn order(a: &Cut, b: &Cut) -> std::cmp::Ordering {
        b.score.total_cmp(&a.score).then_with(|| a.key.cmp(&b.key))
    }
}

fn number(v: &Value) -> Option<f64> {
    match v {
        Value::Int32(n) => Some(f64::from(*n)),
        Value::Int64(n) => Some(*n as f64),
        Value::Double(f) => Some(*f),
        _ => None,
    }
}

/// The operator with its options `d` at `path` of the query, named as the reference's obsolete `knnBeta` named
/// them (`vector` and `k`); [`parse_vector_search`] gives them their `vectorSearch` names.
fn parse(index: &MemIndex, d: &Document, path: &str) -> Result<Operator, SearchError> {
    const OPTIONS: [&str; 5] = ["path", "vector", "k", "filter", "score"];
    if let Some((k, _)) = d.iter().find(|(k, _)| !OPTIONS.contains(k)) {
        return Err(SearchError(format!("\"{path}\" unrecognized field \"{k}\"")));
    }
    let at = |f: &str| format!("{path}.{f}");
    let field = match d.get("path") {
        None => return Err(shape(&at("path"), "is required")),
        Some(Value::String(p)) => p.clone(),
        Some(_) => return Err(shape(&at("path"), "must be a string")),
    };
    let vector = match d.get("vector") {
        None => return Err(shape(&at("vector"), "is required")),
        Some(Value::Array(items)) => items
            .iter()
            .map(|v| number(v).ok_or_else(|| shape(&at("vector"), "must be an array of numbers")))
            .collect::<Result<Vec<_>, _>>()?,
        Some(_) => return Err(shape(&at("vector"), "must be an array of numbers")),
    };
    let k = match d.get("k") {
        None => return Err(shape(&at("k"), "is required")),
        Some(v) => match number(v) {
            Some(n) if n >= 1.0 && n <= MAX_K as f64 => n as usize,
            Some(_) => return Err(shape(&at("k"), "must be within bounds [1..2147483647]")),
            None => return Err(shape(&at("k"), "must be a number")),
        },
    };
    let filter = match d.get("filter") {
        None => None,
        Some(Value::Document(f)) => Some(Box::new(parse_root(index, f)?)),
        Some(_) => return Err(shape(&at("filter"), "must be a document")),
    };
    let score = parse_score(d.get("score"), &at("score"))?;
    Ok(Operator::Knn(Knn { path: field, vector, text: None, k, filter, score, cut: None }))
}

/// The `vectorSearch` operator of `$search` with `queryVector` over a `vector` field; or with `query` text and its
/// optional `model` over an `autoEmbed` or `autoEmbedVector` field (026 FR-038).
pub(super) fn parse_vector_search(
    index: &MemIndex,
    d: &Document,
    path: &str,
) -> Result<Operator, SearchError> {
    const OPTIONS: [&str; 9] = [
        "path",
        "query",
        "queryVector",
        "model",
        "limit",
        "numCandidates",
        "exact",
        "filter",
        "score",
    ];
    if let Some((k, _)) = d.iter().find(|(k, _)| !OPTIONS.contains(k)) {
        return Err(SearchError(format!("\"{path}\" unrecognized field \"{k}\"")));
    }
    if d.get("query").is_some() && d.get("queryVector").is_some() {
        return Err(SearchError(EXACTLY_ONE.to_owned()));
    }
    let text = read_query_text(d, &format!("{path}."))?;
    let mut knn = Document::new();
    for (from, to) in [
        ("path", "path"),
        ("queryVector", "vector"),
        ("limit", "k"),
        ("filter", "filter"),
        ("score", "score"),
    ] {
        if let Some(v) = d.get(from) {
            knn.push(to, v.clone());
        }
    }
    if text.is_some() {
        // The coordinator gives the vector (026 FR-039).
        knn.push("vector", Value::Array(Vec::new()));
    }
    let parsed = parse(index, &knn, path).map_err(|SearchError(m)| {
        SearchError(
            m.replace(&format!("{path}.vector"), &format!("{path}.queryVector"))
                .replace(&format!("{path}.k\""), &format!("{path}.limit\"")),
        )
    })?;
    let Operator::Knn(knn) = parsed else { return Ok(parsed) };
    match text {
        None => Ok(Operator::Knn(knn)),
        Some(text) => {
            let types = super::values::types_at(index.definition(), &knn.path);
            if !types.iter().any(|t| matches!(t, FieldMapping::AutoEmbed(f) if f.form != AutoEmbedForm::SearchAutoEmbedSparse)) {
                return Err(not_auto_embed(&knn.path));
            }
            Ok(Operator::Knn(Knn { text: Some(text), ..knn }))
        }
    }
}

impl Knn {
    /// The query text the coordinator embeds, if the operator has one.
    #[cfg(test)]
    pub(super) fn query_text(&self) -> Option<&QueryText> {
        self.text.as_ref()
    }

    /// The `k` nearest documents of `index` with their scores times `boost`; with a [`Cut`], those of `index` among
    /// the `k` nearest of every segment.
    pub(super) fn scores(
        &self,
        index: &MemIndex,
        boost: f32,
    ) -> Result<BTreeMap<u32, f32>, SearchError> {
        let mut found = self.similarities(index)?;
        match &self.cut {
            Some(cut) => {
                found.retain(|&(doc, s)| index.key_of(doc).is_some_and(|k| cut.admits(s, k)))
            }
            None => {
                found.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
                found.truncate(self.k);
            }
        }
        Ok(found.into_iter().map(|(doc, s)| (doc, s * boost)).collect())
    }

    /// The `k` nearest documents of `index` in the ranking of [`Cut`], for the cut over every segment.
    pub(super) fn nearest(&self, index: &MemIndex) -> Result<Vec<Cut>, SearchError> {
        let mut found: Vec<Cut> = self
            .similarities(index)?
            .into_iter()
            .filter_map(|(doc, score)| Some(Cut { score, key: index.key_of(doc)?.to_vec() }))
            .collect();
        found.sort_by(Cut::order);
        found.truncate(self.k);
        Ok(found)
    }

    /// The similarity of each document of `index` its `filter` selects to the query vector.
    fn similarities(&self, index: &MemIndex) -> Result<Vec<(u32, f32)>, SearchError> {
        if self.text.is_some() && self.vector.is_empty() {
            return Err(not_embedded(&self.path));
        }
        let types = super::values::types_at(index.definition(), &self.path);
        let Some(field) = types.iter().find_map(|t| read_field(t, self.vector.len())) else {
            return Err(SearchError(format!("{} is not indexed as {TYPE_VECTOR}", self.path)));
        };
        if self.vector.len() as i64 != field.dimensions {
            return Err(SearchError(format!(
                "{} field is indexed with {} dimensions but queried with {}",
                field.kind,
                field.dimensions,
                self.vector.len()
            )));
        }
        let allowed = match &self.filter {
            Some(f) => Some(super::eval(index, f)?),
            None => None,
        };
        let score = |doc: u32| match field.kind {
            TYPE_VECTOR => {
                let v = vector_at(index.document(doc)?, &self.path, self.vector.len())?;
                Some(similarity_score(&field.similarity, &self.vector, &v))
            }
            // The best of the passages the index embedded for the document (026 FR-039,
            // FR-041): `scoreMode` `max`, the default of `$vectorSearch`.
            _ => best_of(index.embedded_of(doc, &self.path)?, &field.similarity, &self.vector)
                .map(|(s, _)| s),
        };
        Ok(index
            .live()
            .filter(|doc| allowed.as_ref().is_none_or(|a| a.contains_key(doc)))
            .filter_map(|doc| Some((doc, score(doc)?)))
            .collect())
    }
}

/// The type of a `vector` field of a `search` index, as its errors name it.
const TYPE_VECTOR: &str = "vector";
/// The type name of an automatic embedding field, as its errors name it.
const AUTO_EMBED: &str = "autoEmbed";

/// The field an operator scores: its type name, dimensions and similarity.
struct ReadField {
    kind: &'static str,
    dimensions: i64,
    similarity: String,
}

/// The field `t` maps, if the operator can score it: a `vector` field, or an automatic embedding field. A field
/// stored without `numDimensions` has the model's, which the embedding of the query gave: `queried`.
fn read_field(t: &FieldMapping, queried: usize) -> Option<ReadField> {
    match t {
        FieldMapping::Other(d) => vector_field(d),
        FieldMapping::AutoEmbed(f) if f.form != AutoEmbedForm::SearchAutoEmbedSparse => {
            let quantization = f.quantization.unwrap_or(Quantization::Float);
            Some(ReadField {
                kind: AUTO_EMBED,
                dimensions: f.dimensions.unwrap_or(queried as i64),
                similarity: f
                    .similarity
                    .clone()
                    .unwrap_or_else(|| quantization.default_similarity().to_owned()),
            })
        }
        _ => None,
    }
}

/// A `vector` field of a `search` index, which the definition keeps as given (011 FR-006): its `numDimensions` and
/// `similarity`. None for another type, or a `vector` field without a whole number of dimensions and a similarity of
/// `$vectorSearch`.
fn vector_field(d: &Document) -> Option<ReadField> {
    if d.get("type") != Some(&Value::String(TYPE_VECTOR.to_owned())) {
        return None;
    }
    let dimensions = match d.get("numDimensions")? {
        Value::Int32(n) => i64::from(*n),
        Value::Int64(n) => *n,
        _ => return None,
    };
    match d.get("similarity")? {
        Value::String(s) if SIMILARITIES.contains(&s.as_str()) => {
            Some(ReadField { kind: TYPE_VECTOR, dimensions, similarity: s.clone() })
        }
        _ => None,
    }
}

/// The passage of `passages` that scores best against `query` with `similarity`, and its score;
/// the first of equal ones. Passages of another length than the query's do not score.
fn best_of<'p>(
    passages: &'p [PassageVector],
    similarity: &str,
    query: &[f64],
) -> Option<(f32, &'p PassageVector)> {
    let mut best: Option<(f32, &PassageVector)> = None;
    for p in passages.iter().filter(|p| p.vector.len() == query.len()) {
        let v: Vec<f64> = p.vector.iter().map(|x| f64::from(*x)).collect();
        let s = similarity_score(similarity, query, &v);
        if best.is_none_or(|(b, _)| s > b) {
            best = Some((s, p));
        }
    }
    best
}

/// The path and query vector of the first `vectorSearch` operator of `spec` that names a
/// `queryVector`, in the order the specification names them: the one whose passage
/// `{$meta: "vectorSearchPassage"}` gives after `$search` (026 FR-041).
pub(crate) fn first_vector_query(spec: &Document) -> Option<(String, Vec<f64>)> {
    for (k, v) in spec.iter() {
        let found = match v {
            Value::Document(args) if k == VECTOR_SEARCH => match args.get("queryVector") {
                Some(Value::Array(items)) => match args.get("path") {
                    Some(Value::String(path)) => {
                        let vector: Option<Vec<f64>> = items.iter().map(number).collect();
                        vector.map(|vector| (path.clone(), vector))
                    }
                    _ => None,
                },
                _ => first_vector_query(args),
            },
            Value::Document(d) => first_vector_query(d),
            Value::Array(items) => items.iter().find_map(|i| match i {
                Value::Document(d) => first_vector_query(d),
                _ => None,
            }),
            _ => None,
        };
        if found.is_some() {
            return found;
        }
    }
    None
}

/// The best passage of the automatic embedding field at `path` of the document of `key` against
/// `query` (026 FR-041): where its text is, for `{$meta: "vectorSearchPassage"}`. None for a path
/// that is not such a field or a document without passages there.
pub(crate) fn best_passage(
    index: &MemIndex,
    (path, query): (&str, &[f64]),
    key: &[u8],
) -> Option<FoundPassage> {
    let types = super::values::types_at(index.definition(), path);
    let field = types.iter().find_map(|t| match t {
        FieldMapping::AutoEmbed(_) => read_field(t, query.len()),
        _ => None,
    })?;
    let passages = index.embedded_passages(key, path)?;
    let (_, p) = best_of(passages, &field.similarity, query)?;
    Some(FoundPassage { path: path.to_owned(), ordinal: p.ordinal, start: p.start, end: p.end })
}

/// The operator of `$search` whose passages give `vectorSearchPassage`.
const VECTOR_SEARCH: &str = "vectorSearch";

/// The vector of `len` numbers at `path` of `doc`.
fn vector_at(doc: &Document, path: &str, len: usize) -> Option<Vec<f64>> {
    let Value::Array(items) = value_at(doc, path)? else { return None };
    let v: Option<Vec<f64>> = items.iter().map(number).collect();
    v.filter(|v| v.len() == len)
}

/// The score of `b` against query `a` with `similarity`.
fn similarity_score(similarity: &str, a: &[f64], b: &[f64]) -> f32 {
    let dot: f64 = a.iter().zip(b).map(|(x, y)| x * y).sum();
    match similarity {
        "euclidean" => {
            let d2: f64 = a.iter().zip(b).map(|(x, y)| (x - y) * (x - y)).sum();
            (1.0 / (1.0 + d2)) as f32
        }
        "cosine" => {
            let norm = a.iter().map(|x| x * x).sum::<f64>().sqrt()
                * b.iter().map(|x| x * x).sum::<f64>().sqrt();
            let cos = if norm == 0.0 { 0.0 } else { dot / norm };
            ((1.0 + cos) / 2.0) as f32
        }
        _ => ((1.0 + dot) / 2.0) as f32,
    }
}
