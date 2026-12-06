//! The `sparse` operator of `$search` (026 FR-095, `contracts/embed-index.md`, «Vector disperso»), a TeselaDB
//! extension (DV-126): `{sparse: {path, query}}` over an `autoEmbedSparse` field.
//!
//! The coordinator turns the text into the weights of its tokens before the query goes to the ranges, as it embeds
//! the texts of `vectorSearch` (011 FR-017): [`sparse_queries`] gives the texts with the field each reads, in the
//! order the specification names them, and [`with_query_weights`] gives the specification with each `query`
//! replaced by `weights`, a document of the terms and their weights. The weights come from the model's table, with
//! no model run (`teseladb_embed::sparse`). Each range then scores a document with the sum of the products of those
//! weights by the document's impacts, with Block-Max WAND over the impact lists ([`crate::query::wand`]).

use std::collections::BTreeMap;

use teseladb_bson::{Document, Value};

use super::{Operator, Score, SearchError, parse_score, shape};
use crate::definition::{AutoEmbedField, Definition};
use crate::index::MemIndex;
use crate::index::sparse::sparse_fields;
use crate::query::wand::{ImpactCursor, top_k};

/// The operator's name.
pub(crate) const SPARSE: &str = "sparse";
const PATH: &str = "path";
const QUERY: &str = "query";
const WEIGHTS: &str = "weights";
const SCORE: &str = "score";

/// A `sparse` operator whose weights the coordinator resolved.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Sparse {
    path: String,
    /// The terms of the query with their weights above 0, in the order given.
    weights: Vec<(String, f64)>,
    pub(super) score: Score,
}

/// The text of a `sparse` operator with the field it reads.
#[derive(Clone, Debug, PartialEq)]
pub struct SparseQuery {
    /// The `autoEmbedSparse` field, whose model's tokenizer and table give the weights.
    pub field: AutoEmbedField,
    /// The text.
    pub text: String,
}

/// `sparse` with its options `d` at `path` of the query.
pub(super) fn parse(index: &MemIndex, d: &Document, path: &str) -> Result<Operator, SearchError> {
    const OPTIONS: [&str; 4] = [PATH, QUERY, WEIGHTS, SCORE];
    if let Some((k, _)) = d.iter().find(|(k, _)| !OPTIONS.contains(k)) {
        return Err(SearchError(format!("\"{path}\" unrecognized field \"{k}\"")));
    }
    let at = |f: &str| format!("{path}.{f}");
    let field = match d.get(PATH) {
        None => return Err(shape(&at(PATH), "is required")),
        Some(Value::String(p)) => p.clone(),
        Some(_) => return Err(shape(&at(PATH), "must be a string")),
    };
    let mut fields = Vec::new();
    sparse_fields(&index.definition().mappings, "", &mut fields);
    if !fields.iter().any(|(p, _)| *p == field) {
        return Err(SearchError(format!("{field} is not indexed as autoEmbedSparse")));
    }
    let weights = match d.get(WEIGHTS) {
        Some(Value::Document(w)) => weights_of(w, &at(WEIGHTS))?,
        Some(_) => return Err(shape(&at(WEIGHTS), "must be a document")),
        None if d.get(QUERY).is_some() => {
            return Err(SearchError(format!(
                "the query of {path} was not turned into the weights of its tokens"
            )));
        }
        None => return Err(shape(&at(QUERY), "is required")),
    };
    let score = parse_score(d.get(SCORE), &at(SCORE))?;
    Ok(Operator::Sparse(Sparse { path: field, weights, score }))
}

/// The weights of `w`, numbers by term; those not above 0 add nothing to any score and are left out.
fn weights_of(w: &Document, at: &str) -> Result<Vec<(String, f64)>, SearchError> {
    let mut out = Vec::new();
    for (term, v) in w.iter() {
        let x = match v {
            Value::Int32(n) => f64::from(*n),
            Value::Int64(n) => *n as f64,
            Value::Double(f) => *f,
            _ => return Err(shape(at, "must be a document of numbers")),
        };
        if x > 0.0 {
            out.push((term.to_owned(), x));
        }
    }
    Ok(out)
}

impl Sparse {
    /// The score of each document with an impact of a query term, times `boost`.
    pub(super) fn scores(&self, index: &MemIndex, boost: f32) -> BTreeMap<u32, f32> {
        let Some(field) = index.sparse_field(&self.path) else { return BTreeMap::new() };
        let mut cursors: Vec<ImpactCursor> = self
            .weights
            .iter()
            .filter_map(|(term, w)| {
                let list = field.impacts(term)?;
                Some(ImpactCursor::new(list.iter().map(|(d, x)| (*d, *x)), *w))
            })
            .collect();
        let k = field.len();
        top_k(&mut cursors, k).into_iter().map(|h| (h.doc, h.score as f32 * boost)).collect()
    }
}

/// The texts of the `sparse` operators of `spec` over `definition`, in the order `spec` names them.
#[must_use]
pub fn sparse_queries(definition: &Definition, spec: &Document) -> Vec<SparseQuery> {
    let mut out = Vec::new();
    walk(definition, spec, &mut |found| {
        out.push(found);
        None
    });
    out
}

/// `spec` with the text of each operator [`sparse_queries`] gives replaced by the weights of the same position of
/// `weights`; an operator past the end of `weights` stays as given.
#[must_use]
pub fn with_query_weights(
    definition: &Definition,
    spec: &Document,
    weights: &[Vec<(String, f32)>],
) -> Document {
    let mut next = weights.iter();
    walk(definition, spec, &mut |_| {
        next.next().map(|w| {
            let mut d = Document::new();
            for (term, x) in w {
                d.insert(term.as_str(), f64::from(*x));
            }
            Value::Document(d)
        })
    })
}

/// `doc` rebuilt in order, giving each `sparse` operator with a text over an `autoEmbedSparse` field to `put`, which
/// answers the `weights` that replace its `query`, or `None` to leave it.
fn walk(
    definition: &Definition,
    doc: &Document,
    put: &mut dyn FnMut(SparseQuery) -> Option<Value>,
) -> Document {
    let mut fields = Vec::new();
    sparse_fields(&definition.mappings, "", &mut fields);
    walk_doc(&fields, doc, put)
}

fn walk_doc(
    fields: &[(String, AutoEmbedField)],
    doc: &Document,
    put: &mut dyn FnMut(SparseQuery) -> Option<Value>,
) -> Document {
    let mut out = Document::new();
    for (k, v) in doc.iter() {
        let v = match v {
            Value::Document(d) if k == SPARSE => Value::Document(operator(fields, d, put)),
            other => walk_value(fields, other, put),
        };
        out.push(k, v);
    }
    out
}

fn walk_value(
    fields: &[(String, AutoEmbedField)],
    v: &Value,
    put: &mut dyn FnMut(SparseQuery) -> Option<Value>,
) -> Value {
    match v {
        Value::Document(d) => Value::Document(walk_doc(fields, d, put)),
        Value::Array(items) => {
            Value::Array(items.iter().map(|x| walk_value(fields, x, put)).collect())
        }
        other => other.clone(),
    }
}

/// A `sparse` operator with its `query` replaced, when it reads a text over a sparse field and has no `weights`.
fn operator(
    fields: &[(String, AutoEmbedField)],
    d: &Document,
    put: &mut dyn FnMut(SparseQuery) -> Option<Value>,
) -> Document {
    let (Some(Value::String(path)), Some(Value::String(text)), None) =
        (d.get(PATH), d.get(QUERY), d.get(WEIGHTS))
    else {
        return d.clone();
    };
    let Some((_, field)) = fields.iter().find(|(p, _)| p == path) else { return d.clone() };
    let Some(weights) = put(SparseQuery { field: field.clone(), text: text.clone() }) else {
        return d.clone();
    };
    let mut out = Document::new();
    for (k, v) in d.iter() {
        match k {
            QUERY => out.push(WEIGHTS, weights.clone()),
            _ => out.push(k, v.clone()),
        }
    }
    out
}
