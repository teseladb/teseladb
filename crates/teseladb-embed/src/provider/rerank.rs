//! The rerank of a provider (026 FR-086, `contracts/provider.md`, «Formas de la API», and `contracts/rerank.md`):
//! `POST <endpoint>/v1/rerank` with the query, the texts and the model, answered with a score per text and its index.
//!
//! A rerank is a [`Job`] of [`super::client`] with the same batches, retries and checks as the embeddings: a batch the
//! provider refuses is split until the text at fault is isolated, 429 and 5xx are retried after the growing wait, and
//! an answer is refused whole when a score is missing, repeated, outside the batch or not a finite number. It always
//! takes the provider's `queryKey`. Each text's score comes back as a [`super::TextResult::Score`] with the double
//! the provider wrote, which [`score_of`] reads.

use teseladb_json::{Object, Value};

use super::client::{ClientConfig, Job, TextResult};
use super::response::{FIELD_DATA, FIELD_INDEX, FIELD_TOTAL_TOKENS, FIELD_USAGE, ResponseError};
use super::shapes::{FIELD_MODEL, FIELD_TRUNCATION};

/// The path of a rerank under the endpoint.
pub const RERANK_PATH: &str = "/v1/rerank";
/// The field of the query.
pub const FIELD_QUERY: &str = "query";
/// The field of the texts.
pub const FIELD_DOCUMENTS: &str = "documents";
/// The field of a text's score in the answer.
pub const FIELD_RELEVANCE_SCORE: &str = "relevance_score";

/// The path of a rerank under an endpoint whose own path is `base_path` (empty or starting with `/`).
#[must_use]
pub fn rerank_path(base_path: &str) -> String {
    format!("{}{RERANK_PATH}", base_path.trim_end_matches('/'))
}

/// The JSON body of a rerank of `texts` against `query` with `model`. The provider may cut a pair that is too long,
/// as a cross encoder of the catalog cuts it to its longest input; the field is sent so as not to depend on the
/// provider's default.
#[must_use]
pub fn rerank_body(model: &str, query: &str, texts: &[&str]) -> String {
    let mut o = Object::new();
    o.insert(FIELD_QUERY, Value::String(query.to_owned()));
    let documents: Vec<Value> = texts.iter().map(|t| Value::String((*t).to_owned())).collect();
    o.insert(FIELD_DOCUMENTS, Value::Array(documents));
    o.insert(FIELD_MODEL, Value::String(model.to_owned()));
    o.insert(FIELD_TRUNCATION, Value::Bool(true));
    // A body of strings and a boolean always writes.
    teseladb_json::to_string(&Value::Object(o)).unwrap_or_default()
}

/// The scores of an answer, in the order of the texts, and the tokens it declares.
#[derive(Clone, Debug, PartialEq)]
pub struct Scores {
    /// One score per text.
    pub scores: Vec<f64>,
    /// `usage.total_tokens`, 0 without it.
    pub tokens: u64,
}

/// Reads the answer to a rerank of `texts` texts.
///
/// # Errors
///
/// The [`ResponseError`] of the first check that fails: a body that is not an object with a list `data`, fewer or
/// more scores than texts, an index missing, outside the batch or repeated, a score that is not a finite number.
pub fn parse_scores(body: &[u8], texts: usize) -> Result<Scores, ResponseError> {
    let limits = teseladb_json::Limits { max_depth: 16, max_size: super::MAX_RESPONSE_BYTES };
    let root = teseladb_json::parse_with(body, limits).map_err(|_| ResponseError::Malformed)?;
    let data = root.get(FIELD_DATA).and_then(Value::as_array).ok_or(ResponseError::Malformed)?;
    if data.len() != texts {
        return Err(ResponseError::Count { got: data.len(), want: texts });
    }
    let mut scores: Vec<Option<f64>> = vec![None; texts];
    for item in data {
        let index = item
            .get(FIELD_INDEX)
            .and_then(Value::as_u64)
            .and_then(|i| usize::try_from(i).ok())
            .filter(|i| *i < texts)
            .ok_or(ResponseError::BadIndex)?;
        if scores[index].is_some() {
            return Err(ResponseError::RepeatedIndex(index));
        }
        let score = match item.get(FIELD_RELEVANCE_SCORE) {
            Some(Value::Number(n)) => n.as_f64(),
            _ => return Err(ResponseError::NotANumber { index }),
        };
        if !score.is_finite() {
            return Err(ResponseError::NotFinite { index });
        }
        scores[index] = Some(score);
    }
    let tokens = root
        .get(FIELD_USAGE)
        .and_then(|u| u.get(FIELD_TOTAL_TOKENS))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    // `data` has as many items as texts and no index twice, so every place is filled.
    let scores = scores.into_iter().map(Option::unwrap_or_default).collect();
    Ok(Scores { scores, tokens })
}

/// A job that scores `texts` against `query` with the model of `config`; with `deadline_ms`, it fails as unavailable
/// once no answer can come by then.
#[must_use]
pub fn job(
    config: ClientConfig,
    query: String,
    texts: Vec<String>,
    deadline_ms: Option<u64>,
) -> Job {
    Job::rerank(config, query, texts, deadline_ms)
}

/// The score a rerank job gave one text.
///
/// # Errors
///
/// The reason the provider refused the text alone, or a result that is not a score.
pub fn score_of(result: &TextResult) -> Result<f64, String> {
    match result {
        TextResult::Score(s) => Ok(*s),
        TextResult::Vector(v) => Err(format!("a vector of {} values is not a score", v.len())),
        TextResult::Rejected(why) => Err(why.clone()),
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
#[path = "rerank_tests.rs"]
mod tests;
