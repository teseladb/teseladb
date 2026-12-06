//! The query texts of the `vectorSearch` operators of a `$search` (026 FR-038, FR-039).
//!
//! The coordinator embeds each text once, before the query goes to the ranges (011 FR-017): [`query_texts`] gives
//! the texts with the automatic embedding field each reads, in the order the specification names them, and
//! [`with_query_vectors`] gives the specification with each text replaced by its vector as `queryVector`, which
//! every range then scores against the vectors its index embedded for its documents. Both walk the specification in
//! the same order and take the same operators: a `vectorSearch` with `query` and without `queryVector` whose path is
//! an automatic embedding field and whose text reads. Any other one stays as given, for the operator to refuse with
//! its own error.

use teseladb_bson::{Document, Value};

use super::values::types_at;
use crate::definition::{AutoEmbedField, AutoEmbedForm, Definition, FieldMapping};
use crate::query::vector_search::{QueryText, read_query_text};

/// The operator whose texts are embedded.
const VECTOR_SEARCH: &str = "vectorSearch";
/// The options of the text, which its vector replaces.
const TEXT_OPTIONS: [&str; 2] = ["query", "model"];

/// A query text of a `vectorSearch` operator with the automatic embedding field it reads.
#[derive(Clone, Debug, PartialEq)]
pub struct OperatorText {
    /// The field, with the path the operator names as its source.
    pub field: AutoEmbedField,
    /// The text.
    pub text: QueryText,
}

/// The query texts of the `vectorSearch` operators of `spec` over `definition`, in the order `spec` names them.
#[must_use]
pub fn query_texts(definition: &Definition, spec: &Document) -> Vec<OperatorText> {
    let mut out = Vec::new();
    walk(definition, spec, &mut |found| {
        out.push(found);
        None
    });
    out
}

/// `spec` with the text of each operator [`query_texts`] gives replaced by the vector of the same position of
/// `vectors`, as its `queryVector`; an operator past the end of `vectors` stays as given.
#[must_use]
pub fn with_query_vectors(
    definition: &Definition,
    spec: &Document,
    vectors: &[Vec<f32>],
) -> Document {
    let mut next = vectors.iter();
    walk(definition, spec, &mut |_| next.next().map(|v| vector_value(v)))
}

/// The vector as the numbers of a `queryVector`.
fn vector_value(v: &[f32]) -> Value {
    Value::Array(v.iter().map(|x| Value::Double(f64::from(*x))).collect())
}

/// `doc` rebuilt in order, giving each embedded operator to `put`, which answers the `queryVector` that replaces
/// its `query` and `model`, or `None` to leave it.
fn walk(
    definition: &Definition,
    doc: &Document,
    put: &mut dyn FnMut(OperatorText) -> Option<Value>,
) -> Document {
    let mut out = Document::new();
    for (k, v) in doc.iter() {
        let value = match v {
            Value::Document(args) if k == VECTOR_SEARCH => {
                // The operator first, then the operators of its `filter`, in both walks.
                let vector = operator_text(definition, args).and_then(&mut *put);
                let inner = walk(definition, args, put);
                match vector {
                    Some(vector) => {
                        let mut kept = Document::new();
                        for (ak, av) in inner.iter().filter(|(ak, _)| !TEXT_OPTIONS.contains(ak)) {
                            kept.push(ak, av.clone());
                        }
                        Value::Document(kept.with("queryVector", vector))
                    }
                    None => Value::Document(inner),
                }
            }
            _ => walk_value(definition, v, put),
        };
        out.push(k, value);
    }
    out
}

fn walk_value(
    definition: &Definition,
    v: &Value,
    put: &mut dyn FnMut(OperatorText) -> Option<Value>,
) -> Value {
    match v {
        Value::Document(d) => Value::Document(walk(definition, d, put)),
        Value::Array(items) => {
            Value::Array(items.iter().map(|i| walk_value(definition, i, put)).collect())
        }
        other => other.clone(),
    }
}

/// The text of the `vectorSearch` operator `args` and the automatic embedding field at its path.
fn operator_text(definition: &Definition, args: &Document) -> Option<OperatorText> {
    if args.get("queryVector").is_some() {
        return None;
    }
    let Some(Value::String(path)) = args.get("path") else { return None };
    let text = read_query_text(args, "").ok().flatten()?;
    let field = types_at(definition, path).into_iter().find_map(|t| match t {
        // A sparse field reads its text with the `sparse` operator.
        FieldMapping::AutoEmbed(f) if f.form != AutoEmbedForm::SearchAutoEmbedSparse => Some(f),
        _ => None,
    })?;
    let field = AutoEmbedField {
        source: if field.source.is_empty() { path.clone() } else { field.source },
        ..field
    };
    Some(OperatorText { field, text })
}
