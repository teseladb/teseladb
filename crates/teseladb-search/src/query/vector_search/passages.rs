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
            // The reference search server's words for another name (1.70.6, 026 T203).
            Some(Value::String(s)) => Err(SearchError(format!(
                "{SCORE_MODE}: \"{s}\" is not supported. Accepted values are \"{SCORE_MODE_MAX}\" \
                 or \"{SCORE_MODE_AVG}\""
            ))),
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

/// The `$meta` name of a result's best passage.
pub const VECTOR_SEARCH_PASSAGE: &str = "vectorSearchPassage";
/// Field of the passage document: its ordinal.
pub const PASSAGE_ORDINAL: &str = "ordinal";
/// Field of the passage document: its first byte.
pub const PASSAGE_START: &str = "start";
/// Field of the passage document: the byte after its last.
pub const PASSAGE_END: &str = "end";
/// Field of the passage document: its text.
pub const PASSAGE_TEXT: &str = "text";

/// What `{$meta: "vectorSearchPassage"}` gives for passage `p` of `doc`: its ordinal, its offsets
/// and its text, read from the document as the query reads it (026 FR-041). For `array` the text is
/// in the element of index `ordinal`. Offsets that do not fall on the text's characters give a
/// `null` text.
pub fn passage_meta(doc: &Document, p: &crate::indexer::FoundPassage) -> Document {
    let value = match crate::query::search::value_at(doc, &p.path) {
        Some(Value::Array(items)) => items.get(p.ordinal as usize),
        other => other,
    };
    let text = match value {
        Some(Value::String(s)) => s.get(p.start as usize..p.end as usize),
        _ => None,
    };
    let int = |n: u32| i32::try_from(n).map_or(Value::Int64(i64::from(n)), Value::Int32);
    let d = Document::new()
        .with(PASSAGE_ORDINAL, int(p.ordinal))
        .with(PASSAGE_START, int(p.start))
        .with(PASSAGE_END, int(p.end));
    d.with(PASSAGE_TEXT, text.map_or(Value::Null, Value::from))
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

    /// 026 T135 (FR-041): the passage of `{$meta: "vectorSearchPassage"}` is read from the
    /// document: the bytes of the field's string, or of the array's element for `array`.
    #[test]
    fn the_passage_text_is_read_from_the_document() {
        use crate::indexer::FoundPassage;
        let p = |path: &str, ordinal, start, end| FoundPassage {
            path: path.to_owned(),
            ordinal,
            start,
            end,
        };
        let doc = Document::new()
            .with("_id", 1)
            .with("t", "el gato negro")
            .with("a", Value::Array(vec!["uno".into(), 5.into(), "tres cuatro".into()]))
            .with("n", Document::new().with("t", "año nuevo"));
        let meta = |f: FoundPassage| passage_meta(&doc, &f);
        let want = |ordinal: i32, start: i32, end: i32, text: Option<&str>| {
            let d = Document::new()
                .with(PASSAGE_ORDINAL, ordinal)
                .with(PASSAGE_START, start)
                .with(PASSAGE_END, end);
            match text {
                Some(t) => d.with(PASSAGE_TEXT, t),
                None => d.with(PASSAGE_TEXT, Value::Null),
            }
        };
        assert_eq!(meta(p("t", 1, 3, 13)), want(1, 3, 13, Some("gato negro")));
        assert_eq!(meta(p("a", 2, 5, 11)), want(2, 5, 11, Some("cuatro")));
        assert_eq!(meta(p("n.t", 0, 0, 4)), want(0, 0, 4, Some("año")));
        // A document whose text no longer has those bytes gives no text.
        assert_eq!(meta(p("t", 0, 3, 40)), want(0, 3, 40, None));
        assert_eq!(meta(p("n.t", 0, 0, 2)), want(0, 0, 2, None), "inside a character");
        assert_eq!(meta(p("a", 1, 0, 1)), want(1, 0, 1, None), "not a string");
    }
}
