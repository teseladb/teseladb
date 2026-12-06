//! The `$rerank` of the searches of the graph index (026 T330, FR-086, `contracts/rerank.md`): the
//! code's stage of the pipeline runs over the documents the search found, with the scores the
//! cross encoder gave on a simulated inference thread.

use std::collections::BTreeMap;

use teseladb_bson::{Document, RawDoc, RawValue, Value};
use teseladb_exec::expr::Ctx;
use teseladb_exec::pipeline::meta::SCORE;
use teseladb_exec::pipeline::rerank::{RerankAsk, unavailable};
use teseladb_exec::pipeline::{Env, Pipeline};
use teseladb_mql::{Extensions, MqlError, NoExtensions};

use teseladb_embed::encoder::job::Embedding;
use teseladb_types::{Nanos, Rng};

use super::Search;
use super::graph::CROSS_MODEL;
use super::inference::{Inference, RerankPoll};
use crate::checkers::embed::graph::{RerankLog, value_bits};

/// The field of a document the stage reads.
const PATH: &str = "t";
/// The document's place in the stage's input.
const ID: &str = "_id";

/// The environment of the stage: the scores of the texts, as the inference thread gave them.
struct Scored<'a> {
    scores: &'a BTreeMap<String, f64>,
}

impl Env for Scored<'_> {
    fn ext(&self) -> &dyn Extensions {
        &NoExtensions
    }

    fn vars(&self) -> Option<&Document> {
        None
    }

    fn collection(&self, _: &str) -> Result<Vec<Document>, MqlError> {
        Ok(Vec::new())
    }

    fn random(&self) -> f64 {
        0.5
    }

    fn rerank(&self, ask: &RerankAsk<'_>) -> Result<Vec<f64>, MqlError> {
        ask.texts
            .iter()
            .map(|t| self.scores.get(*t).copied().ok_or_else(|| unavailable(ask.model)))
            .collect()
    }
}

/// The stage `{$rerank: {query: {text: query}, path: "t", numDocsToRerank: num_docs, model}}`.
fn stage(query: &str, num_docs: usize) -> Pipeline {
    let spec = Document::new()
        .with("query", Document::new().with("text", query))
        .with("path", PATH)
        .with(teseladb_names::RERANK_NUM_DOCS, i32::try_from(num_docs).unwrap_or(i32::MAX))
        .with("model", CROSS_MODEL);
    let stage = Document::new().with(teseladb_names::STAGE_RERANK, spec);
    let holder = Document::new().with("p", Value::Array(vec![Value::Document(stage)]));
    let bytes = holder.to_bytes().expect("a small pipeline");
    let raw = RawDoc::from_bytes(&bytes).expect("the pipeline's bytes");
    let Some(RawValue::Array(stages)) = raw.get("p") else { unreachable!("written above") };
    let stages: Vec<RawValue<'_>> = stages.iter().collect();
    Pipeline::parse_command(&stages, &Ctx::default(), true).expect("a valid $rerank")
}

/// What the stage gives for `input`, each document with its text, against `query` with
/// `num_docs`, the cross encoder's `scores` by text: each document with the bits of its score,
/// `None` for one the stage did not score.
///
/// # Errors
///
/// The stage's own error.
pub(crate) fn run(
    query: &str,
    num_docs: usize,
    input: &[(Vec<u8>, String)],
    scores: &BTreeMap<String, f64>,
) -> Result<Vec<(Vec<u8>, Option<u64>)>, MqlError> {
    let docs: Vec<Document> = input
        .iter()
        .enumerate()
        .map(|(i, (_, t))| {
            Document::new().with(ID, i32::try_from(i).unwrap_or(i32::MAX)).with(PATH, t.as_str())
        })
        .collect();
    let (out, metas) =
        stage(query, num_docs).run_with_meta(docs, None, &Scored { scores }, false)?;
    let metas = metas.unwrap_or_default();
    Ok(out
        .iter()
        .enumerate()
        .map(|(n, d)| {
            let i = match d.get(ID) {
                Some(Value::Int32(i)) => usize::try_from(*i).unwrap_or(usize::MAX),
                other => unreachable!("the stage keeps the input's {ID}: {other:?}"),
            };
            let score = match metas.get(n).and_then(|m| m.get(SCORE)) {
                Some(Value::Double(s)) => Some(value_bits(*s)),
                _ => None,
            };
            (input[i].0.clone(), score)
        })
        .collect())
}

/// A searcher's `$rerank`: who asks, on which node, for which search, and the texts of what it
/// read.
pub(super) struct Ask<'a> {
    pub(super) client: u32,
    pub(super) node: u32,
    pub(super) search: &'a Search,
    pub(super) texts: &'a BTreeMap<Vec<u8>, String>,
}

/// Where a searcher's `$rerank` is.
pub(super) enum Step {
    /// The cross encoder has not answered yet.
    Wait,
    /// No inference thread answered before the search's deadline, or the stage failed:
    /// `EmbeddingInferenceUnavailable`.
    Unavailable,
    /// The stage ran.
    Done(RerankLog),
}

/// The step of `ask`'s `$rerank` over `found`, the documents its search found best first, at
/// `now`: it asks the inference threads for the scores, and once they come runs the stage.
pub(super) fn step(
    inference: &mut Inference,
    ask: &Ask<'_>,
    found: &[(Vec<u8>, u32)],
    deadline: Nanos,
    (now, rng): (Nanos, &mut Rng),
) -> Step {
    let s = ask.search;
    let input: Vec<(Vec<u8>, String)> = found
        .iter()
        .filter_map(|(k, _)| ask.texts.get(k).map(|t| (k.clone(), t.clone())))
        .collect();
    let texts: Vec<&str> = input.iter().map(|(_, t)| t.as_str()).collect();
    let results = match inference.poll_rerank((ask.client, ask.node), &s.query, &texts, now, rng) {
        RerankPoll::Wait if now > deadline => return Step::Unavailable,
        RerankPoll::Wait => return Step::Wait,
        RerankPoll::Scores(r) => r,
    };
    let scores: Option<BTreeMap<String, f64>> = texts
        .iter()
        .zip(&results)
        .map(|(t, r)| match r {
            Ok(Embedding::Score(x)) => Some(((*t).to_owned(), f64::from(*x))),
            _ => None,
        })
        .collect();
    let Some(scores) = scores.filter(|_| results.len() == texts.len()) else {
        return Step::Unavailable;
    };
    match run(&s.query, s.num_docs, &input, &scores) {
        Ok(output) => Step::Done(RerankLog {
            mark: s.mark,
            query: s.query.clone(),
            num_docs: s.num_docs,
            input: input.into_iter().map(|(k, _)| k).collect(),
            output,
        }),
        Err(_) => Step::Unavailable,
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn the_stage_orders_the_scored_documents_and_leaves_the_rest_behind() {
        let input: Vec<(Vec<u8>, String)> = [("a", "w1 lago"), ("b", "w2 rio"), ("c", "w3 isla")]
            .iter()
            .map(|(k, t)| (k.as_bytes().to_vec(), (*t).to_owned()))
            .collect();
        let scores = BTreeMap::from([
            ("w1 lago".to_owned(), 0.25),
            ("w2 rio".to_owned(), 1.5),
            ("w3 isla".to_owned(), 9.0),
        ]);
        let out = run("rio", 2, &input, &scores).expect("the stage runs");
        let keys: Vec<&[u8]> = out.iter().map(|(k, _)| k.as_slice()).collect();
        assert_eq!(keys, [&b"b"[..], b"a", b"c"]);
        assert_eq!(out[0].1, Some(1.5f64.to_bits()));
        assert_eq!(out[2].1, None);
        // A text without a score: the node answers that no thread serves the model.
        assert!(run("rio", 3, &input, &BTreeMap::new()).is_err());
    }
}
