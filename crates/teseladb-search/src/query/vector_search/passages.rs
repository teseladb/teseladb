//! A search over passages (026 FR-041, `contracts/embed-index.md` «Consulta»): the candidates are
//! passages, the results are documents. Each document comes once, scored by
//! `nestedOptions.scoreMode`: `max` (the default) gives its best passage's score, `avg` the mean of
//! its passages among the candidates, as a parent document scores its matching children.
//! `numCandidates` and `limit` count documents, as with nested embeddings: the candidates of an
//! approximate search are the passages of the first `numCandidates` documents in score order.

use std::collections::BTreeMap;

use teseladb_bson::{Document, Value};

use super::super::search::SearchError;

/// The option of `$vectorSearch` that holds `scoreMode`.
pub const NESTED_OPTIONS: &str = "nestedOptions";
/// The field of [`NESTED_OPTIONS`] that names how a document's passages score it.
pub const SCORE_MODE: &str = "scoreMode";
/// `scoreMode`: the best passage.
pub const SCORE_MODE_MAX: &str = "max";
/// `scoreMode`: the mean of the passages among the candidates.
pub const SCORE_MODE_AVG: &str = "avg";

/// How a document's passages among the candidates score it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScoreMode {
    /// The best passage's score.
    #[default]
    Max,
    /// The mean of the passages' scores.
    Avg,
}

impl ScoreMode {
    /// `nestedOptions` of a `$vectorSearch` spec: its `scoreMode`, `max` when absent.
    pub fn parse(spec: &Document) -> Result<ScoreMode, SearchError> {
        let options = match spec.get(NESTED_OPTIONS) {
            None => return Ok(ScoreMode::Max),
            Some(Value::Document(d)) => d,
            Some(_) => {
                return Err(SearchError(format!("\"{NESTED_OPTIONS}\" must be a document")));
            }
        };
        if let Some((k, _)) = options.iter().find(|(k, _)| *k != SCORE_MODE) {
            return Err(SearchError(format!("\"{NESTED_OPTIONS}\" unrecognized field \"{k}\"")));
        }
        let at = format!("{NESTED_OPTIONS}.{SCORE_MODE}");
        match options.get(SCORE_MODE) {
            None => Ok(ScoreMode::Max),
            Some(Value::String(s)) if s == SCORE_MODE_MAX => Ok(ScoreMode::Max),
            Some(Value::String(s)) if s == SCORE_MODE_AVG => Ok(ScoreMode::Avg),
            Some(_) => Err(SearchError(format!(
                "\"{at}\" must be one of [{SCORE_MODE_MAX}, {SCORE_MODE_AVG}]"
            ))),
        }
    }
}

/// A candidate passage: its document, its score and what the caller keeps of it.
#[derive(Clone, Debug, PartialEq)]
pub struct Candidate<K, P> {
    /// The document it belongs to.
    pub doc: K,
    /// Its score.
    pub score: f32,
    /// The passage.
    pub passage: P,
}

/// A document of the result: its score by the mode and its best passage.
#[derive(Clone, Debug, PartialEq)]
pub struct Grouped<K, P> {
    /// The document.
    pub doc: K,
    /// Its score.
    pub score: f32,
    /// Its best passage among the candidates.
    pub best: P,
}

/// The documents `candidates` are passages of, at most `documents` of them in the order of their
/// best passage (equal scores in document order), each scored by `mode`, best first.
pub fn group<K: Ord + Clone, P: Clone>(
    mut candidates: Vec<Candidate<K, P>>,
    documents: usize,
    mode: ScoreMode,
) -> Vec<Grouped<K, P>> {
    candidates.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.doc.cmp(&b.doc)));
    // The documents in the order of their best passage, and the sum and count of their passages.
    let mut order: Vec<Grouped<K, P>> = Vec::new();
    let mut sums: BTreeMap<K, (usize, f64, u32)> = BTreeMap::new();
    for c in candidates {
        match sums.get_mut(&c.doc) {
            Some((_, sum, count)) => {
                *sum += f64::from(c.score);
                *count += 1;
            }
            None if order.len() < documents => {
                sums.insert(c.doc.clone(), (order.len(), f64::from(c.score), 1));
                order.push(Grouped { doc: c.doc, score: c.score, best: c.passage });
            }
            None => {}
        }
    }
    if mode == ScoreMode::Avg {
        for (place, sum, count) in sums.values() {
            order[*place].score = (sum / f64::from(*count)) as f32;
        }
        order.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.doc.cmp(&b.doc)));
    }
    order
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    fn c(doc: u8, score: f32, passage: u32) -> Candidate<u8, u32> {
        Candidate { doc, score, passage }
    }

    #[test]
    fn groups_by_document_with_the_best_passage() {
        let all = vec![c(1, 0.5, 0), c(2, 0.8, 0), c(1, 0.9, 1), c(3, 0.1, 0), c(2, 0.2, 1)];
        let max = group(all.clone(), 10, ScoreMode::Max);
        let got: Vec<(u8, f32, u32)> = max.iter().map(|g| (g.doc, g.score, g.best)).collect();
        assert_eq!(got, [(1, 0.9, 1), (2, 0.8, 0), (3, 0.1, 0)]);
        let avg = group(all.clone(), 10, ScoreMode::Avg);
        let got: Vec<(u8, f32, u32)> = avg.iter().map(|g| (g.doc, g.score, g.best)).collect();
        assert_eq!(got, [(1, 0.7, 1), (2, 0.5, 0), (3, 0.1, 0)]);
        // Two documents: the passages of a third do not count.
        assert_eq!(group(all, 2, ScoreMode::Max).len(), 2);
        assert!(group(Vec::<Candidate<u8, u32>>::new(), 5, ScoreMode::Avg).is_empty());
    }
}
