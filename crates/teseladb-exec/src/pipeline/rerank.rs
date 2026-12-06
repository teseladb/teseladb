//! `$rerank` (026 FR-086, FR-088, `contracts/rerank.md`): the stage scores the documents it receives with a model of
//! rerank and gives them in the order of that score, which it leaves in `{$meta: "score"}`.

use teseladb_bson::{Document, RawValue, Value};
use teseladb_mql::{ErrorCode, MqlError};

use super::Env;
use super::errors::{BAD_VALUE, FAILED_TO_PARSE, error, missing_field, unknown_field, wrong_type};
use super::meta::{Meta, SCORE};
use crate::expr::arith::raw_type_name;

/// The most documents one stage scores (`contracts/rerank.md`, «Topes y presupuestos»).
pub const MAX_DOCS: u32 = 1_000;

/// The pairs of query and text one call of [`Env::rerank`] scores: the stage asks for the time left between two
/// calls, so that `maxTimeMS` stops it inside its budget.
pub const SCORE_BATCH: usize = 32;

/// The node's code when no inference threads serve the model (`EmbeddingInferenceUnavailable`, 026 FR-085).
pub const INFERENCE_UNAVAILABLE: ErrorCode =
    ErrorCode { code: 1_000_000_006, name: "EmbeddingInferenceUnavailable" };

/// What the stage asks its environment to score: the model, the query text and the texts of the documents.
#[derive(Clone, Copy, Debug)]
pub struct RerankAsk<'a> {
    /// The model `model` names.
    pub model: &'a str,
    /// `query.text`.
    pub query: &'a str,
    /// The text of each document, in the order of the stage's input.
    pub texts: &'a [&'a str],
}

/// The answer of an environment without inference threads.
#[must_use]
pub fn unavailable(model: &str) -> MqlError {
    error(
        INFERENCE_UNAVAILABLE,
        format!("rerank model {model} needs inference threads, which this node does not run"),
    )
}

/// A parsed `$rerank`.
#[derive(Clone, Debug)]
pub struct Rerank {
    query: String,
    paths: Vec<String>,
    num_docs: u32,
    model: String,
}

/// The stage's name, as its errors give it.
const STAGE: &str = teseladb_names::STAGE_RERANK;

/// The code of an environment that answers a number of scores other than the texts it was given.
const INTERNAL_ERROR: ErrorCode = ErrorCode { code: 1, name: "InternalError" };

impl Rerank {
    /// Reads `$rerank` with the fields of the documentation (`query.text`, `path`, `numDocsToRerank`, `model`).
    pub fn parse(v: RawValue<'_>) -> Result<Rerank, MqlError> {
        let RawValue::Document(d) = v else {
            return Err(error(
                FAILED_TO_PARSE,
                format!(
                    "The {STAGE} stage specification must be an object, found {}",
                    raw_type_name(v)
                ),
            ));
        };
        let (mut query, mut paths, mut num_docs, mut model) = (None, None, None, None);
        for (k, x) in d.iter() {
            match k {
                "query" => query = Some(query_text(x)?),
                "path" => paths = Some(paths_of(x)?),
                teseladb_names::RERANK_NUM_DOCS => num_docs = Some(num_docs_of(x)?),
                "model" => model = Some(model_of(x)?),
                other => return Err(unknown_field(STAGE, other)),
            }
        }
        Ok(Rerank {
            query: query.ok_or_else(|| missing_field(STAGE, "query"))?,
            paths: paths.ok_or_else(|| missing_field(STAGE, "path"))?,
            num_docs: num_docs
                .ok_or_else(|| missing_field(STAGE, teseladb_names::RERANK_NUM_DOCS))?,
            model: model.ok_or_else(|| missing_field(STAGE, "model"))?,
        })
    }

    /// The model it scores with.
    #[must_use]
    pub fn model(&self) -> &str {
        &self.model
    }

    /// The text `path` gives `doc`: the strings of its fields, one after another on their own lines; `None` when no
    /// field holds a string that is not empty.
    fn text_of(&self, doc: &Document) -> Option<String> {
        let found: Vec<&str> = self.paths.iter().filter_map(|p| string_at(doc, p)).collect();
        (!found.is_empty()).then(|| found.join("\n"))
    }

    /// The documents and their metadata in the order of their score (026 FR-086, FR-088): the first
    /// `numDocsToRerank` documents with text in `path` are scored [`SCORE_BATCH`] at a time, with the time left asked
    /// between two calls, and come first by their score, highest first, in the order they came when two scores are
    /// equal, each with its score in `{$meta: "score"}`; the documents not scored follow in the order they came.
    pub(crate) fn run(
        &self,
        docs: Vec<Document>,
        metas: Vec<Meta>,
        env: &dyn Env,
    ) -> Result<(Vec<Document>, Vec<Meta>), MqlError> {
        let cap = usize::try_from(self.num_docs).unwrap_or(usize::MAX);
        let picked: Vec<(usize, String)> = docs
            .iter()
            .enumerate()
            .filter_map(|(i, d)| self.text_of(d).map(|t| (i, t)))
            .take(cap)
            .collect();
        let mut scores = Vec::with_capacity(picked.len());
        for chunk in picked.chunks(SCORE_BATCH) {
            env.interrupted()?;
            let texts: Vec<&str> = chunk.iter().map(|(_, t)| t.as_str()).collect();
            let ask = RerankAsk { model: &self.model, query: &self.query, texts: &texts };
            let got = env.rerank(&ask)?;
            if got.len() != texts.len() {
                return Err(error(
                    INTERNAL_ERROR,
                    format!(
                        "rerank model {} gave {} scores for {} texts",
                        self.model,
                        got.len(),
                        texts.len()
                    ),
                ));
            }
            scores.extend(got);
        }
        env.interrupted()?;
        let mut ranked: Vec<(usize, f64)> = picked.iter().map(|(i, _)| *i).zip(scores).collect();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
        let mut slots: Vec<Option<(Document, Meta)>> =
            docs.into_iter().zip(metas).map(Some).collect();
        let mut out_docs = Vec::with_capacity(slots.len());
        let mut out_metas = Vec::with_capacity(slots.len());
        for (i, score) in ranked {
            if let Some((d, m)) = slots[i].take() {
                let mut scored = m;
                scored.insert(SCORE.to_owned(), Value::Double(score));
                out_docs.push(d);
                out_metas.push(scored);
            }
        }
        for (d, m) in slots.into_iter().flatten() {
            out_docs.push(d);
            out_metas.push(m);
        }
        Ok((out_docs, out_metas))
    }
}

/// The string at dotted `path` of `doc`, through embedded documents; `None` for anything else or an empty string.
fn string_at<'d>(doc: &'d Document, path: &str) -> Option<&'d str> {
    let mut parts = path.split('.');
    let mut at = doc.get(parts.next()?)?;
    for part in parts {
        let Value::Document(d) = at else { return None };
        at = d.get(part)?;
    }
    match at {
        Value::String(s) if !s.is_empty() => Some(s.as_str()),
        _ => None,
    }
}

/// `query`: a document with `text`, a string that is not empty.
fn query_text(x: RawValue<'_>) -> Result<String, MqlError> {
    let field = format!("{STAGE}.query");
    let RawValue::Document(q) = x else { return Err(wrong_type(&field, x, "type 'object'")) };
    let mut text = None;
    for (k, v) in q.iter() {
        match (k, v) {
            ("text", RawValue::String("")) => {
                return Err(error(BAD_VALUE, format!("{field}.text must not be empty")));
            }
            ("text", RawValue::String(s)) => text = Some(s.to_owned()),
            ("text", other) => {
                return Err(wrong_type(&format!("{field}.text"), other, "type 'string'"));
            }
            (other, _) => return Err(unknown_field(&field, other)),
        }
    }
    text.ok_or_else(|| missing_field(&field, "text"))
}

/// `path`: a field or a list of fields, none empty.
fn paths_of(x: RawValue<'_>) -> Result<Vec<String>, MqlError> {
    let field = format!("{STAGE}.path");
    let none = || error(BAD_VALUE, format!("{field} must name at least one field"));
    match x {
        RawValue::String("") => Err(none()),
        RawValue::String(s) => Ok(vec![s.to_owned()]),
        RawValue::Array(items) => {
            let mut out = Vec::new();
            for item in items.iter() {
                match item {
                    RawValue::String("") => return Err(none()),
                    RawValue::String(s) => out.push(s.to_owned()),
                    other => return Err(wrong_type(&field, other, "type 'string'")),
                }
            }
            if out.is_empty() {
                return Err(none());
            }
            Ok(out)
        }
        other => Err(wrong_type(&field, other, "types '[string, array]'")),
    }
}

/// `numDocsToRerank`: a whole number from 1 to [`MAX_DOCS`].
fn num_docs_of(x: RawValue<'_>) -> Result<u32, MqlError> {
    let field = teseladb_names::RERANK_NUM_DOCS;
    let n = match x {
        RawValue::Int32(n) => f64::from(n),
        RawValue::Int64(n) => n as f64,
        RawValue::Double(n) => n,
        other => {
            return Err(wrong_type(
                &format!("{STAGE}.{field}"),
                other,
                "types '[int, long, double]'",
            ));
        }
    };
    let shown = crate::expr::values::display(&Value::from(x));
    if n.fract() != 0.0 || !n.is_finite() {
        return Err(error(
            BAD_VALUE,
            format!("BSON field '{field}' must be a whole number, actual value '{shown}'"),
        ));
    }
    if n < 1.0 {
        return Err(error(
            BAD_VALUE,
            format!("BSON field '{field}' value must be >= 1, actual value '{shown}'"),
        ));
    }
    if n > f64::from(MAX_DOCS) {
        return Err(error(
            BAD_VALUE,
            format!("BSON field '{field}' value must be <= {MAX_DOCS}, actual value '{shown}'"),
        ));
    }
    Ok(n as u32)
}

/// `model`: a name that is not empty.
fn model_of(x: RawValue<'_>) -> Result<String, MqlError> {
    match x {
        RawValue::String("") => Err(error(BAD_VALUE, format!("{STAGE}.model must name a model"))),
        RawValue::String(s) => Ok(s.to_owned()),
        other => Err(wrong_type(&format!("{STAGE}.model"), other, "type 'string'")),
    }
}
