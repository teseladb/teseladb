//! The query of `$vectorSearch` as the reference search server reads it (011 FR-005, FR-017): its fields in the
//! order the reference search server checks them, the prefilter's shape and the checks against the index
//! definition, each with the reference search server's message (code 8). What the reference server checks before (`limit` a
//! positive number, `filter` an object and a valid query) is the pipeline's.
//!
//! Measured on a 9.0.4 replica set with the reference search server 1.70.6 (01-11-2026): `index`, `path`, `exact`,
//! `numCandidates`, `limit`, the query vector and the filter are checked in that order, before
//! the index is looked up; then the path, the dimensions and the filter's paths against the
//! index. A filter value is a boolean, an `ObjectId`, a number, a string, a date, a UUID or
//! `null`, and a field's operators are `$gt`, `$gte`, `$lt`, `$lte`, `$eq`, `$ne`, `$in`, `$nin`,
//! `$exists` and `$not`, joined by `$and`, `$or` and `$nor`.

use teseladb_bson::{Document, Value};

use super::search::{SearchError, VECTOR_STORED_SOURCE_MISSING};
use crate::definition::graph::{OVERSAMPLING, OVERSAMPLING_RANGE, RESCORE};
use crate::definition::{
    AutoEmbedField, Quantization, StoredSource, VectorDefinition, VectorField,
};

pub mod passages;

pub use passages::ScoreMode;

/// The highest `numCandidates`.
pub const MAX_CANDIDATES: i64 = 10_000;

/// The operators of a filter field, as the reference search server lists them.
const FIELD_OPERATORS: [&str; 10] =
    ["$gt", "$gte", "$lt", "$lte", "$eq", "$ne", "$in", "$nin", "$exists", "$not"];

/// The operators joining filter clauses.
const JOINS: [&str; 3] = ["$and", "$or", "$nor"];

/// The message of a filter value of a type the reference search server does not filter on.
const FILTER_TYPES: &str = "must be a boolean, objectId, number, string, date, uuid, or null";

/// A `$vectorSearch` query.
#[derive(Clone, Debug, PartialEq)]
pub struct VectorQuery {
    /// The index name.
    pub index: String,
    /// The path of the vectors.
    pub path: String,
    /// `exact: true`: every document is scored.
    pub exact: bool,
    /// Candidates of an approximate search (0 with `exact`).
    pub num_candidates: usize,
    /// How many documents it gives.
    pub limit: usize,
    /// The query vector: `queryVector`, or the embedding of [`VectorQuery::text`] once the
    /// coordinator has it (026 FR-039), empty until then.
    pub vector: Vec<f32>,
    /// `query` with text, over an `autoEmbed` field (026 FR-038).
    pub text: Option<QueryText>,
    /// The prefilter, as given.
    pub filter: Option<Document>,
    /// The paths the prefilter reads, in the order given.
    pub filter_paths: Vec<String>,
    /// `nestedOptions.scoreMode`: how the passages of a document score it (026 FR-041).
    pub score_mode: ScoreMode,
    /// `returnStoredSource`: the documents come back as the index's `storedSource` keeps them
    /// (026 FR-076).
    pub return_stored_source: bool,
    /// `explainOptions.traceDocumentIds`: the `_id` values `explain` traces (026 FR-075).
    pub trace_ids: Vec<Value>,
    /// `searchNodePreference.key`, accepted and without effect (DV-124).
    pub node_preference: Option<String>,
    /// `parentFilter`, as given: over an index with `nestedRoot`, the prefilter of the documents
    /// while `filter` reads their nested elements; without it, a filter of the documents beside
    /// `filter` (026 FR-073).
    pub parent_filter: Option<Document>,
    /// The paths `parentFilter` reads, in the order given.
    pub parent_filter_paths: Vec<String>,
    /// `oversampling`: in this query, instead of the field's (026 FR-092).
    pub oversampling: Option<usize>,
    /// `rescore`: in this query, instead of the field's (026 FR-092).
    pub rescore: Option<bool>,
}

/// The prefilter of the documents over an index with `nestedRoot` (026 FR-073).
pub const PARENT_FILTER: &str = "parentFilter";

/// The option of `$vectorSearch` that returns what the index keeps (026 FR-076).
pub const RETURN_STORED_SOURCE: &str = "returnStoredSource";
/// The options `explain` reads (026 FR-075).
pub const EXPLAIN_OPTIONS: &str = "explainOptions";
/// The documents `explain` traces.
pub const TRACE_DOCUMENT_IDS: &str = "traceDocumentIds";
/// Which search node answers; every node of TeselaDB answers alike (DV-124).
pub const SEARCH_NODE_PREFERENCE: &str = "searchNodePreference";
/// Why a traced document did not come back: the prefilter left it out.
pub const DROP_FILTER: &str = "FILTER";
/// It was scored, past `limit`: the reference's word (the reference search server 1.70.6, 026 T203).
pub const DROP_LIMIT: &str = "LimitCap";
/// The search did not reach it among its candidates.
pub const DROP_NOT_CANDIDATE: &str = "NOT_CANDIDATE";
/// It has no vector the index takes at the path.
pub const DROP_NO_VECTOR: &str = "NO_VECTOR";
/// The index has no document with that `_id`.
pub const DROP_NOT_FOUND: &str = "NOT_FOUND";

/// `explainOptions.traceDocumentIds` of `spec`: the `_id` values to trace, in the order given.
fn trace_ids(spec: &Document) -> Result<Vec<Value>, SearchError> {
    let options = match spec.get(EXPLAIN_OPTIONS) {
        None => return Ok(Vec::new()),
        Some(Value::Document(d)) => d,
        Some(_) => return Err(shape(EXPLAIN_OPTIONS, "must be a document")),
    };
    if let Some((k, _)) = options.iter().find(|(k, _)| *k != TRACE_DOCUMENT_IDS) {
        return Err(SearchError(format!("\"{EXPLAIN_OPTIONS}\" unrecognized field \"{k}\"")));
    }
    match options.get(TRACE_DOCUMENT_IDS) {
        None => Ok(Vec::new()),
        Some(Value::Array(ids)) => Ok(ids.clone()),
        Some(_) => {
            Err(shape(&format!("{EXPLAIN_OPTIONS}.{TRACE_DOCUMENT_IDS}"), "must be an array"))
        }
    }
}

/// `searchNodePreference.key` of `spec`, read and kept: every node of TeselaDB answers alike.
fn node_preference(spec: &Document) -> Result<Option<String>, SearchError> {
    let pref = match spec.get(SEARCH_NODE_PREFERENCE) {
        None => return Ok(None),
        Some(Value::Document(d)) => d,
        Some(_) => return Err(shape(SEARCH_NODE_PREFERENCE, "must be a document")),
    };
    if let Some((k, _)) = pref.iter().find(|(k, _)| *k != "key") {
        return Err(SearchError(format!(
            "\"{SEARCH_NODE_PREFERENCE}\" unrecognized field \"{k}\""
        )));
    }
    let at = format!("{SEARCH_NODE_PREFERENCE}.key");
    match pref.get("key") {
        None => Err(shape(&at, "is required")),
        Some(Value::String(k)) => Ok(Some(k.clone())),
        Some(_) => Err(shape(&at, "must be a string")),
    }
}

/// The text of a query that the coordinator embeds with the model of the index's field (026
/// FR-038, FR-039), and the model the query names, if it names one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueryText {
    /// The text, whole: the reference embeds a query without truncation, and the embedding
    /// answers for a text longer than its model.
    pub text: String,
    /// `model`, beside `query`.
    pub model: Option<String>,
}

/// The error of both or neither of `query` and `queryVector` (measured on the reference search
/// server 1.70.6).
pub(crate) const EXACTLY_ONE: &str =
    "Exactly one and only one of query and queryVector can be present";

/// The error of `query` with text over a path that is not an automatic embedding field.
pub(crate) fn not_auto_embed(path: &str) -> SearchError {
    SearchError(format!("{path} is not indexed as autoEmbed"))
}

/// The error of a query text the coordinator has not embedded yet.
pub(crate) fn not_embedded(path: &str) -> SearchError {
    SearchError(format!("query text of {path} is not embedded"))
}

/// The error of `$vectorSearch` with text over a path the index embeds no text of, in the words of
/// the reference search server 1.79.1 (026 T202).
fn not_defined_in(path: &str, index: &str) -> SearchError {
    SearchError(format!("Path '{path}' is not defined in Automated Embedding index '{index}'"))
}

/// The reference search server 1.79.1's error of a missing or empty query text (026 T202).
const EMPTY_QUERY_TEXT: &str =
    "'query' field cannot be empty when querying Automated Embedding index";

/// The text of `query` at `at`: the reference's documented form `{text}`, or the text itself,
/// as the reference search server 1.79.1 also took it. Empty or blank text embeds nothing. The
/// errors of its shape are that server's own, which name no path (026 T202).
fn query_text(v: &Value, at: &str) -> Result<String, SearchError> {
    let text = match v {
        Value::String(s) => s,
        Value::Document(d) => {
            if let Some((k, _)) = d.iter().find(|(k, _)| *k != "text") {
                return Err(SearchError(format!("\"{at}\" unrecognized field \"{k}\"")));
            }
            match d.get("text") {
                None => return Err(SearchError(EMPTY_QUERY_TEXT.to_owned())),
                Some(Value::String(s)) => s,
                Some(_) => return Err(shape("text", "must be a string")),
            }
        }
        other => {
            return Err(SearchError(format!(
                "query must be a string or document, but got {}",
                bson_type(other)
            )));
        }
    };
    if text.trim().is_empty() {
        return Err(SearchError(EMPTY_QUERY_TEXT.to_owned()));
    }
    Ok(text.clone())
}

/// `query` and `model` of `spec`, their names in messages behind `prefix`; checked after
/// `queryVector`, so that both are never there.
pub(crate) fn read_query_text(
    spec: &Document,
    prefix: &str,
) -> Result<Option<QueryText>, SearchError> {
    let at = |f: &str| format!("{prefix}{f}");
    let text = match spec.get("query") {
        None => None,
        Some(v) => Some(query_text(v, &at("query"))?),
    };
    let model = match spec.get("model") {
        None => None,
        Some(Value::String(m)) => Some(m.clone()),
        Some(_) => return Err(shape(&at("model"), "must be a string")),
    };
    match (text, model) {
        (Some(text), model) => Ok(Some(QueryText { text, model })),
        (None, Some(_)) => Err(SearchError(format!(
            "\"{}\" can only be set with \"{}\"",
            at("model"),
            at("query")
        ))),
        (None, None) => Ok(None),
    }
}

fn shape(path: &str, what: &str) -> SearchError {
    SearchError(format!("\"{path}\" {what}"))
}

/// A string field: `None` when absent.
fn string(spec: &Document, name: &str) -> Result<Option<String>, SearchError> {
    match spec.get(name) {
        None => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(shape(name, "must be a string")),
    }
}

/// An integer field as the reference search server reads it: an integral number; `None` when absent.
fn integer(spec: &Document, name: &str) -> Result<Option<i64>, SearchError> {
    let n = match spec.get(name) {
        None => return Ok(None),
        Some(Value::Int32(n)) => i64::from(*n),
        Some(Value::Int64(n)) => *n,
        // Saturating: an infinity or a double beyond 64 bits keeps its sign out of 32 bits.
        Some(Value::Double(d)) if d.is_infinite() || d.fract() == 0.0 => *d as i64,
        Some(Value::Double(_)) => return Err(shape(name, "must be an integer")),
        // The reference search server's own wording.
        Some(_) => return Err(shape(name, "must be a integer")),
    };
    // Measured in `m88.js` of lane 3.
    match i32::try_from(n) {
        Ok(_) => Ok(Some(n)),
        Err(_) if n < 0 => Err(shape(name, "underflowed, must fit in a 32 bit integer")),
        Err(_) => Err(shape(name, "overflowed, must fit in a 32 bit integer")),
    }
}

/// The reference search server's name of a BSON type.
fn bson_type(v: &Value) -> &'static str {
    match v {
        Value::Double(_) => "DOUBLE",
        Value::String(_) => "STRING",
        Value::Document(_) => "DOCUMENT",
        Value::Array(_) => "ARRAY",
        Value::Binary { .. } => "BINARY",
        Value::Undefined => "UNDEFINED",
        Value::ObjectId(_) => "OBJECT_ID",
        Value::Boolean(_) => "BOOLEAN",
        Value::DateTime(_) => "DATE_TIME",
        Value::Null => "NULL",
        Value::Regex { .. } => "REGULAR_EXPRESSION",
        Value::Int32(_) => "INT32",
        Value::Timestamp { .. } => "TIMESTAMP",
        Value::Int64(_) => "INT64",
        Value::Decimal128(_) => "DECIMAL128",
        Value::MinKey => "MIN_KEY",
        Value::MaxKey => "MAX_KEY",
        _ => "JAVASCRIPT",
    }
}

/// The query vector: an array of numbers, every one finite.
fn query_vector(v: &Value) -> Result<Vec<f32>, SearchError> {
    let Value::Array(items) = v else {
        return Err(shape("queryVector", "Unexpected type found when parsing vector"));
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let x = match item {
            Value::Int32(n) => *n as f32,
            Value::Int64(n) => *n as f32,
            Value::Double(d) => *d as f32,
            other => {
                return Err(SearchError(format!(
                    "Unsupported BsonValue type: {}",
                    bson_type(other)
                )));
            }
        };
        out.push(x);
    }
    if let Some(i) = out.iter().position(|x| !x.is_finite()) {
        return Err(SearchError(format!(
            "'queryVector' contains a non-finite value (Infinity or NaN) at position [{i}]. All values in \"queryVector\" must be finite."
        )));
    }
    Ok(out)
}

/// The category of a filter value whose type the reference search server filters on.
fn category(v: &Value) -> Option<u8> {
    match v {
        Value::Boolean(_) => Some(0),
        Value::ObjectId(_) => Some(1),
        Value::Int32(_) | Value::Int64(_) | Value::Double(_) => Some(2),
        Value::String(_) => Some(3),
        Value::DateTime(_) => Some(4),
        Value::Binary { subtype: 4, .. } => Some(5),
        Value::Null => Some(6),
        _ => None,
    }
}

/// Checks the operators of filter field `path` (`at` is its name in messages).
fn check_operators(ops: &Document, at: &str) -> Result<(), SearchError> {
    if !ops.iter().any(|(k, _)| FIELD_OPERATORS.contains(&k)) {
        let all = FIELD_OPERATORS.join(", ");
        return Err(shape(at, &format!("at least one of [{all}] must be present")));
    }
    for (op, v) in ops.iter() {
        let here = format!("{at}.{op}");
        match op {
            "$eq" | "$ne" => {
                category(v).ok_or_else(|| shape(&here, FILTER_TYPES))?;
            }
            "$gt" | "$gte" | "$lt" | "$lte" => match category(v) {
                Some(6) => return Err(shape(&here, "Type is not supported: NULL")),
                Some(_) => {}
                None => return Err(shape(&here, FILTER_TYPES)),
            },
            "$in" | "$nin" => {
                let Value::Array(items) = v else { return Err(shape(&here, "must be an array")) };
                if items.is_empty() {
                    return Err(shape(&here, "cannot be empty"));
                }
                let mut seen = None;
                for (i, item) in items.iter().enumerate() {
                    let c = match category(item) {
                        Some(6) => {
                            return Err(shape(
                                &format!("{here}[{i}]"),
                                "value type cannot be null",
                            ));
                        }
                        Some(c) => c,
                        None => return Err(shape(&format!("{here}[{i}]"), FILTER_TYPES)),
                    };
                    if seen.is_some_and(|s| s != c) {
                        return Err(shape(&here, "must have elements of the same type"));
                    }
                    seen = Some(c);
                }
            }
            "$exists" => {
                if !matches!(v, Value::Boolean(_)) {
                    return Err(shape(&here, "must be a boolean"));
                }
            }
            "$not" => match v {
                Value::Document(inner) => check_operators(inner, at)?,
                _ => {
                    return Err(shape(
                        at,
                        &format!(
                            "at least one of [{all}] must be present",
                            all = FIELD_OPERATORS.join(", ")
                        ),
                    ));
                }
            },
            _ => {}
        }
    }
    Ok(())
}

/// Checks a filter document (`at` is its name in messages) and collects its paths.
fn check_filter(doc: &Document, at: &str, paths: &mut Vec<String>) -> Result<(), SearchError> {
    for (k, v) in doc.iter() {
        if JOINS.contains(&k) {
            let Value::Array(clauses) = v else { return Err(shape(at, FILTER_TYPES)) };
            for (i, clause) in clauses.iter().enumerate() {
                let here = format!("{at}[{i}]");
                match clause {
                    Value::Document(d) => check_filter(d, &here, paths)?,
                    _ => return Err(shape(&here, FILTER_TYPES)),
                }
            }
            continue;
        }
        match v {
            Value::Document(ops) if ops.iter().next().is_some_and(|(o, _)| o.starts_with('$')) => {
                check_operators(ops, &format!("{at}.{k}"))?;
            }
            // The reference search server names the filter, not the field, for a value it does not filter on.
            other => {
                category(other).ok_or_else(|| shape(at, FILTER_TYPES))?;
            }
        }
        if !paths.iter().any(|p| p == k) {
            paths.push(k.to_owned());
        }
    }
    Ok(())
}

/// Which code a refused `$vectorSearch` answers with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueryCode {
    /// The reference search server's own error, which reaches the client as code 8.
    Reference,
    /// A wrong value of an option TeselaDB adds (`BadValue`, 026 `contracts/embed-index.md`).
    BadValue,
}

/// A `$vectorSearch` the query reader refuses: its message and its code.
#[derive(Clone, Debug, PartialEq)]
pub struct VectorQueryError(pub String, pub QueryCode);

impl From<SearchError> for VectorQueryError {
    fn from(e: SearchError) -> VectorQueryError {
        VectorQueryError(e.0, QueryCode::Reference)
    }
}

impl From<VectorQueryError> for SearchError {
    fn from(e: VectorQueryError) -> SearchError {
        SearchError(e.0)
    }
}

impl VectorQuery {
    /// Reads a `$vectorSearch` as the reference search server does, before looking up its index,
    /// then the options TeselaDB adds.
    ///
    /// # Errors
    ///
    /// The reference search server's (code 8), then `BadValue` for a wrong `oversampling` or
    /// `rescore`.
    pub fn parse(spec: &Document) -> Result<VectorQuery, VectorQueryError> {
        let read = VectorQuery::read(spec)?;
        let (oversampling, rescore) = VectorQuery::rerank(spec, read.exact)
            .map_err(|e| VectorQueryError(e.0, QueryCode::BadValue))?;
        Ok(VectorQuery { oversampling, rescore, ..read })
    }

    /// The fields of `spec` the reference search server reads, in its order.
    fn read(spec: &Document) -> Result<VectorQuery, SearchError> {
        let index = string(spec, "index")?.ok_or_else(|| shape("index", "is required"))?;
        let path = string(spec, "path")?.ok_or_else(|| shape("path", "is required"))?;
        let exact = match spec.get("exact") {
            None => false,
            Some(Value::Boolean(b)) => *b,
            Some(_) => return Err(shape("exact", "must be a boolean")),
        };
        let candidates = integer(spec, "numCandidates")?;
        let num_candidates = match (exact, candidates) {
            (true, Some(_)) => {
                return Err(shape(
                    "numCandidates",
                    "must be omitted when \"exact\" is set to true",
                ));
            }
            (true, None) => 0,
            (false, None) => {
                return Err(SearchError(
                    "numCandidates is required for approximate vector search".to_owned(),
                ));
            }
            (false, Some(n)) if !(1..=MAX_CANDIDATES).contains(&n) => {
                let what = format!("must be within bounds [1..{MAX_CANDIDATES}]");
                return Err(shape("numCandidates", &what));
            }
            (false, Some(n)) => n as usize,
        };
        let limit = integer(spec, "limit")?.ok_or_else(|| shape("limit", "is required"))?;
        let limit = i32::try_from(limit)
            .map_err(|_| shape("limit", "overflowed, must fit in a 32 bit integer"))?;
        let limit = usize::try_from(limit).unwrap_or(0);
        if !exact && limit > num_candidates {
            return Err(SearchError(
                "limit should be less than or equal to numCandidates".to_owned(),
            ));
        }
        let vector = match (spec.get("query"), spec.get("queryVector")) {
            (None, Some(v)) => query_vector(v)?,
            (Some(_), None) => Vec::new(),
            _ => return Err(SearchError(EXACTLY_ONE.to_owned())),
        };
        let text = read_query_text(spec, "")?;
        let mut filter_paths = Vec::new();
        let filter = match spec.get("filter") {
            None => None,
            Some(Value::Document(f)) => {
                check_filter(f, "filter", &mut filter_paths)?;
                Some(f.clone())
            }
            Some(_) => return Err(shape("filter", FILTER_TYPES)),
        };
        let score_mode = ScoreMode::parse(spec)?;
        let return_stored_source = match spec.get(RETURN_STORED_SOURCE) {
            None => false,
            Some(Value::Boolean(b)) => *b,
            Some(_) => return Err(shape(RETURN_STORED_SOURCE, "must be a boolean")),
        };
        let (trace_ids, node_preference) = (trace_ids(spec)?, node_preference(spec)?);
        let mut parent_filter_paths = Vec::new();
        let parent_filter = match spec.get(PARENT_FILTER) {
            None => None,
            Some(Value::Document(f)) => {
                check_filter(f, PARENT_FILTER, &mut parent_filter_paths)?;
                Some(f.clone())
            }
            Some(_) => return Err(shape(PARENT_FILTER, FILTER_TYPES)),
        };
        Ok(VectorQuery {
            parent_filter,
            parent_filter_paths,
            return_stored_source,
            trace_ids,
            node_preference,
            index,
            path,
            exact,
            num_candidates,
            limit,
            vector,
            text,
            filter,
            filter_paths,
            score_mode,
            oversampling: None,
            rescore: None,
        })
    }

    /// `oversampling` and `rescore` of `spec` (026 FR-092): neither with `exact`, which scores
    /// every vector whole.
    fn rerank(spec: &Document, exact: bool) -> Result<(Option<usize>, Option<bool>), SearchError> {
        let given = [OVERSAMPLING, RESCORE].into_iter().find(|n| spec.get(n).is_some());
        if let Some(name) = given.filter(|_| exact) {
            return Err(shape(name, "must be omitted when \"exact\" is set to true"));
        }
        let oversampling = match integer(spec, OVERSAMPLING)? {
            None => None,
            Some(n) if OVERSAMPLING_RANGE.contains(&n) => usize::try_from(n).ok(),
            Some(_) => {
                let (lo, hi) = (OVERSAMPLING_RANGE.start(), OVERSAMPLING_RANGE.end());
                return Err(shape(OVERSAMPLING, &format!("must be within bounds [{lo}..{hi}]")));
            }
        };
        let rescore = match spec.get(RESCORE) {
            None => None,
            Some(Value::Boolean(b)) => Some(*b),
            Some(_) => return Err(shape(RESCORE, "must be a boolean")),
        };
        Ok((oversampling, rescore))
    }

    /// The automatic embedding field a query with text reads: the field of the definition whose
    /// text is at the query's path (026 FR-038).
    pub fn text_field<'d>(
        &self,
        def: &'d VectorDefinition,
    ) -> Result<&'d AutoEmbedField, SearchError> {
        def.fields
            .iter()
            .find_map(|f| match f {
                VectorField::AutoEmbed(a) if a.source == self.path => Some(a),
                _ => None,
            })
            .ok_or_else(|| not_defined_in(&self.path, &self.index))
    }

    /// Checks the query against a `vectorSearch` definition: its path is a vector field, or an
    /// automatic embedding field for a query with text, of as many dimensions as the query
    /// vector, and each filter path a `filter` field. Gives that field's dimensions, similarity
    /// and quantization.
    pub fn check(
        &self,
        def: &VectorDefinition,
    ) -> Result<(i64, String, Option<String>), SearchError> {
        let field = match &self.text {
            Some(_) => self.embedded_field(def)?,
            None => def
                .fields
                .iter()
                .find_map(|f| match f {
                    VectorField::Vector { path, dimensions, similarity, quantization, .. }
                        if *path == self.path =>
                    {
                        Some((*dimensions, similarity.clone(), quantization.clone()))
                    }
                    _ => None,
                })
                .ok_or_else(|| SearchError(format!("{} is not indexed as vector", self.path)))?,
        };
        if usize::try_from(field.0).ok() != Some(self.vector.len()) {
            return Err(SearchError(format!(
                "vector field is indexed with {} dimensions but queried with {}",
                field.0,
                self.vector.len()
            )));
        }
        let whole = field.2.as_deref().is_none_or(|q| {
            q == crate::vector::Quantization::None.name() || q == Quantization::Float.name()
        });
        let asked =
            [(OVERSAMPLING, self.oversampling.is_some()), (RESCORE, self.rescore.is_some())];
        if let Some((name, _)) = asked.iter().find(|(_, set)| *set).filter(|_| whole) {
            return Err(shape(
                name,
                "needs a field with \"quantization\" \"scalar\" or \"binary\"",
            ));
        }
        if self.return_stored_source && def.stored_source == StoredSource::None {
            return Err(SearchError(VECTOR_STORED_SOURCE_MISSING.to_owned()));
        }
        // Without `nestedRoot`, `parentFilter` filters the documents with `filter`, as the
        // reference search server 1.70.6 does (026 FR-073, T203).
        for p in self.filter_paths.iter().chain(&self.parent_filter_paths) {
            let filtered =
                def.fields.iter().any(|f| matches!(f, VectorField::Filter { path } if path == p));
            if !filtered {
                return Err(SearchError(format!("Path '{p}' needs to be indexed as filter")));
            }
        }
        Ok(field)
    }

    /// The dimensions, similarity and quantization of the automatic embedding field of a query
    /// with text, once the coordinator has embedded the text. A field stored without
    /// `numDimensions` has the model's, which the embedding gives.
    fn embedded_field(
        &self,
        def: &VectorDefinition,
    ) -> Result<(i64, String, Option<String>), SearchError> {
        let f = self.text_field(def)?;
        if self.vector.is_empty() {
            return Err(not_embedded(&self.path));
        }
        let quantization = f.quantization.unwrap_or(Quantization::Float);
        let dimensions = f.dimensions.unwrap_or(self.vector.len() as i64);
        let similarity =
            f.similarity.clone().unwrap_or_else(|| quantization.default_similarity().to_owned());
        Ok((dimensions, similarity, Some(quantization.name().to_owned())))
    }
}

/// The error of a `$vectorSearch` on an index of type `search`.
pub fn not_vector(path: &str) -> SearchError {
    SearchError(format!("{path} must be indexed as \"vector\"."))
}

/// The error of `$search` or `$searchMeta` on an index of type `vectorSearch`.
pub fn not_search(index: &str) -> SearchError {
    SearchError(format!("Cannot execute $search over vectorSearch index '{index}'"))
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
