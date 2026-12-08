//! The `$search` specification over an index (011 FR-002, T022): its operator, checked with the
//! errors the reference search server 1.70.6 gives (measured on a 9.0.4 replica set, 01-11-2026), and the scored
//! documents it selects. `compound` adds the scores of its `must` and `should` clauses in 32-bit
//! floats, `filter` matches without scoring, `mustNot` excludes, and a `compound` with only
//! `mustNot` returns every other document at score 0.

use std::collections::BTreeMap;

use teseladb_bson::{Document, Value};

use crate::index::{Fuzzy, Hit, IndexError, MemIndex};
use crate::query::top;

/// The operators the reference search server knows, in its order.
pub const OPERATORS: [&str; 23] = [
    "autocomplete",
    "compound",
    "embeddedDocument",
    "equals",
    "exists",
    "geoShape",
    "geoWithin",
    "hasAncestor",
    "hasRoot",
    "in",
    "knnBeta",
    "moreLikeThis",
    "near",
    "phrase",
    "queryString",
    "range",
    "regex",
    "search",
    "span",
    "term",
    "text",
    "vectorSearch",
    "wildcard",
];

/// The options of a `$search` beside its operator that this layer leaves to the stage.
const STAGE_OPTIONS: [&str; 10] = [
    "index",
    "highlight",
    "count",
    "sort",
    "scoreDetails",
    "returnStoredSource",
    "searchAfter",
    "searchBefore",
    "concurrent",
    "tracking",
];

/// A `$search` the index cannot run: the reference search server's message (code 8, `UnknownError`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchError(pub String);

impl From<IndexError> for SearchError {
    fn from(e: IndexError) -> SearchError {
        SearchError(match e {
            IndexError::Analyzer(name) => format!("references non-existent analyzers: {name}"),
            IndexError::Analysis(message) => message,
        })
    }
}

fn shape(path: &str, what: &str) -> SearchError {
    SearchError(format!("\"{path}\" {what}"))
}

/// How an operator's score is changed.
#[derive(Clone, Debug, PartialEq)]
enum Score {
    /// As computed.
    Plain,
    /// Multiplied by a number.
    Boost(f32),
    /// Multiplied by the number at a path of the document (0 without one).
    BoostPath(String),
    /// Replaced by a number.
    Constant(f32),
    /// Replaced by an expression over it.
    Function(function::Expr),
}

/// An operator.
#[derive(Clone, Debug, PartialEq)]
enum Operator {
    Text {
        query: Vec<String>,
        paths: Vec<String>,
        fuzzy: Option<Fuzzy>,
        score: Score,
    },
    Exists {
        path: String,
        score: Score,
    },
    Phrase {
        query: Vec<String>,
        paths: Vec<String>,
        slop: u32,
        score: Score,
    },
    /// `wildcard` or `regex`.
    Pattern(pattern::Pattern),
    /// `equals`, `in`, `range` or `near`.
    Values(values::ValueOp),
    /// `knnBeta`.
    Knn(knn::Knn),
    /// `sparse`, over an `autoEmbedSparse` field (026 FR-095).
    Sparse(sparse::Sparse),
    /// The documents with a term of `path` between the bounds, each with whether it is
    /// inclusive (`queryString`'s `[a TO b]`): a constant score.
    TermRange {
        path: String,
        lower: Option<(String, bool)>,
        upper: Option<(String, bool)>,
        score: Score,
    },
    /// Nothing (a `queryString` of only excluded clauses).
    Empty,
    /// Every document, scored 1 (a `facet` collector without an operator).
    All,
    /// `text` with `matchCriteria: "all"`: each query string on each path counts only in the
    /// documents with all its terms (measured).
    AllTerms(Box<Operator>),
    /// An operator whose scores `score` changes as a whole.
    Scored(Box<Operator>, Score),
    /// `embeddedDocument`.
    Embedded(embedded::Embedded),
    /// `hasRoot`: its operator, run on the documents that hold the elements.
    HasRoot(Document),
    /// `hasAncestor`: its operator, run on the elements of `path` that hold the elements, at
    /// `at` of the query.
    HasAncestor {
        path: String,
        operator: Document,
        score: Score,
        at: String,
    },
    /// Scores already computed, by document number (`hasRoot` inside `embeddedDocument`).
    Precomputed(BTreeMap<u32, f32>),
    /// The scores elements take from the documents that hold them (`hasRoot`, `hasAncestor`).
    Passed(embedded::Passed),
    /// `geoWithin`, `geoShape` or `near` on a `geo` field.
    Geo(geo::Geo),
    /// `autocomplete`.
    Autocomplete(autocomplete::Autocomplete),
    /// `text` or `phrase` with `synonyms`.
    Synonyms(synonyms::Synonyms),
    /// `span`, with its score option.
    Span(span::Span, Score),
    Compound {
        must: Vec<Operator>,
        should: Vec<Operator>,
        filter: Vec<Operator>,
        must_not: Vec<Operator>,
        minimum: usize,
        /// Whether a boost of the whole `compound` weighs its clauses (their term queries then
        /// explain as `weight(… in n)`).
        weighted: bool,
    },
}

/// The scored documents `spec` selects in `index`, best first.
pub fn run(index: &MemIndex, spec: &Document) -> Result<Vec<Hit>, SearchError> {
    run_cut(index, spec, &KnnCuts::default())
}

/// [`run`] on one segment of an index of several, with the [`KnnCuts`] of `spec` over every segment.
pub fn run_cut(index: &MemIndex, spec: &Document, cuts: &KnnCuts) -> Result<Vec<Hit>, SearchError> {
    let op = parse_cut(index, spec, cuts)?;
    let scores = eval(index, &op)?;
    Ok(index.hits(scores))
}

/// Where each `knnBeta` and `vectorSearch` operator of a query, in the order of [`knn_operators`], ends its `k`
/// nearest documents over every segment of an index (F011 of the probador): its `k`-th document there, or `None`
/// when the segments hold no more than `k` documents for it. Each segment ranks its own documents, so without the
/// cut every segment gave its own `k` nearest and an index of two segments (a collection over two partitions, 003
/// FR-012) gave twice the `limit`.
#[derive(Clone, Debug, Default)]
pub struct KnnCuts(Vec<Option<knn::Cut>>);

/// The [`KnnCuts`] of `spec` over `segments`, the segments of one index. None to apply with one segment, or when
/// `spec` has no `knnBeta` or `vectorSearch` operator.
pub fn knn_cuts(segments: &[&MemIndex], spec: &Document) -> Result<KnnCuts, SearchError> {
    if segments.len() < 2 {
        return Ok(KnnCuts::default());
    }
    let mut ranked: Vec<(usize, Vec<knn::Cut>)> = Vec::new();
    for index in segments {
        let mut op = parse_root(index, spec)?;
        let found = knn_operators(&mut op);
        if found.is_empty() {
            return Ok(KnnCuts::default());
        }
        ranked.resize_with(found.len(), || (0, Vec::new()));
        for (knn, (k, all)) in found.into_iter().zip(&mut ranked) {
            *k = knn.k;
            all.extend(knn.nearest(index)?);
        }
    }
    let cuts = ranked
        .into_iter()
        .map(|(k, mut all)| {
            all.sort_by(knn::Cut::order);
            (all.len() > k).then(|| all.swap_remove(k - 1))
        })
        .collect();
    Ok(KnnCuts(cuts))
}

/// The `knnBeta` and `vectorSearch` operators of `op`, in the order the clauses of `compound` give them.
fn knn_operators(op: &mut Operator) -> Vec<&mut knn::Knn> {
    fn walk<'o>(op: &'o mut Operator, out: &mut Vec<&'o mut knn::Knn>) {
        match op {
            Operator::Knn(k) => out.push(k),
            Operator::Scored(inner, _) | Operator::AllTerms(inner) => walk(inner, out),
            Operator::Compound { must, should, filter, must_not, .. } => {
                for o in must.iter_mut().chain(should).chain(filter).chain(must_not) {
                    walk(o, out);
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(op, &mut out);
    out
}

/// The operator of `spec` in `index`, its `knnBeta` and `vectorSearch` operators cut where `cuts` says.
fn parse_cut(index: &MemIndex, spec: &Document, cuts: &KnnCuts) -> Result<Operator, SearchError> {
    let mut op = parse_root(index, spec)?;
    with_cuts(&mut op, cuts);
    Ok(op)
}

/// Puts `cuts` in the `knnBeta` and `vectorSearch` operators of `op`.
fn with_cuts(op: &mut Operator, cuts: &KnnCuts) {
    if cuts.0.is_empty() {
        return;
    }
    for (knn, cut) in knn_operators(op).into_iter().zip(&cuts.0) {
        knn.cut = cut.clone();
    }
}

/// The options that read results past the best ones, so that [`run_top`] does not apply.
const READ_PAST_THE_BEST: [&str; 3] = ["sort", "searchAfter", "searchBefore"];

/// Whether the first `k` documents of `spec` are its `k` best by score ([`run_top`]): it has no
/// `sort`, `searchAfter` or `searchBefore`.
pub fn top_applies(spec: &Document) -> bool {
    READ_PAST_THE_BEST.iter().all(|k| spec.get(k).is_none())
}

/// The first `k` documents of [`run`] (FR-030, T058). A `text` without `fuzzy` whose score is
/// its own or boosted, alone or as the one `must` clause of a `compound` with only `filter` and
/// `mustNot` besides, runs as Block-Max WAND over its clauses ([`top::best`]); the clauses of a
/// `compound` that do not score are evaluated first into the roaring bitmap of the document
/// numbers they keep, which the iterator jumps through. Any other operator is evaluated whole.
pub fn run_top(index: &MemIndex, spec: &Document, k: usize) -> Result<Vec<Hit>, SearchError> {
    run_top_cut(index, spec, k, &KnnCuts::default())
}

/// [`run_top`] on one segment of an index of several, with the [`KnnCuts`] of `spec` over every segment.
pub fn run_top_cut(
    index: &MemIndex,
    spec: &Document,
    k: usize,
    cuts: &KnnCuts,
) -> Result<Vec<Hit>, SearchError> {
    let op = parse_cut(index, spec, cuts)?;
    let Some((text, keep)) = wand_shape(&op) else {
        let mut hits = index.hits(eval(index, &op)?);
        hits.truncate(k);
        return Ok(hits);
    };
    let Operator::Text { query, paths, score, .. } = text else { unreachable!("a text operator") };
    let lists = index.text_clauses(query, paths, boost_of(score))?;
    let candidates = match keep {
        None => None,
        Some((filter, must_not)) => {
            let filter: Vec<_> = filter.iter().map(|o| eval(index, o)).collect::<Result<_, _>>()?;
            let excluded: Vec<_> =
                must_not.iter().map(|o| eval(index, o)).collect::<Result<_, _>>()?;
            let kept = index.live().filter(|doc| {
                filter.iter().all(|f| f.contains_key(doc))
                    && !excluded.iter().any(|e| e.contains_key(doc))
            });
            Some(teseladb_index::roaring::Roaring::from_ids(kept))
        }
    };
    let best = top::best(&lists, candidates.as_ref(), k, |d| index.key_of(d));
    Ok(best.into_iter().map(|b| Hit { key: b.key.to_vec(), score: b.score }).collect())
}

/// The clauses that run as one Block-Max WAND with [`run_top`]: the `text` operator, and the
/// `filter` and `mustNot` clauses that give its candidates, if any.
type WandShape<'o> = (&'o Operator, Option<(&'o [Operator], &'o [Operator])>);

/// `op` as a [`WandShape`], when it has one.
fn wand_shape(op: &Operator) -> Option<WandShape<'_>> {
    let plain_text = |o: &Operator| {
        matches!(o, Operator::Text { fuzzy: None, score: Score::Plain | Score::Boost(_), .. })
    };
    match op {
        o if plain_text(o) => Some((o, None)),
        Operator::Compound { must, should, filter, must_not, minimum: 0, .. }
            if must.len() == 1 && should.is_empty() && plain_text(&must[0]) =>
        {
            Some((&must[0], Some((filter, must_not))))
        }
        _ => None,
    }
}

/// The explanations of the scores `spec` gives the documents of `keys` (`scoreDetails`).
pub fn explain(
    index: &MemIndex,
    spec: &Document,
    keys: &[Vec<u8>],
) -> Result<Vec<(Vec<u8>, crate::index::Explanation)>, SearchError> {
    explain_cut(index, spec, keys, &KnnCuts::default())
}

/// [`explain`] on one segment of an index of several, with the [`KnnCuts`] of `spec` over every segment.
pub fn explain_cut(
    index: &MemIndex,
    spec: &Document,
    keys: &[Vec<u8>],
    cuts: &KnnCuts,
) -> Result<Vec<(Vec<u8>, crate::index::Explanation)>, SearchError> {
    let op = parse_cut(index, spec, cuts)?;
    let ids: Vec<u32> = keys.iter().filter_map(|k| index.id_of(k)).collect();
    let mut by_id = explain::explain_all(index, &op, &ids)?;
    Ok(keys.iter().filter_map(|k| Some((k.clone(), by_id.remove(&index.id_of(k)?)?))).collect())
}

/// The highlights `spec` asks for of the document of `key`, `None` without `highlight`.
pub fn highlights(
    index: &MemIndex,
    spec: &Document,
    key: &[u8],
) -> Result<Option<Value>, SearchError> {
    let Some(v) = spec.get("highlight") else { return Ok(None) };
    let h = highlight::parse(index, v)?;
    let op = parse_root(index, spec)?;
    Ok(index.document_of(key).map(|d| h.of(index, &op, d)))
}

/// Whether `spec` asks for `scoreDetails`.
pub fn wants_details(spec: &Document) -> bool {
    matches!(spec.get("scoreDetails"), Some(Value::Boolean(true)))
}

/// The document of `$searchMeta` (and `$$SEARCH_META`) for `spec`: the count of the documents
/// it selects, as `lowerBound` unless `count.type` is `total` (measured: the count is exact),
/// and the buckets of its `facet` collector.
pub fn meta(index: &MemIndex, spec: &Document) -> Result<Document, SearchError> {
    let partial = meta_partial(index, spec)?;
    meta_finish(index, spec, &partial)
}

/// What one segment counts for [`meta`]: the documents it selects and its facets' counts.
pub fn meta_partial(index: &MemIndex, spec: &Document) -> Result<facet::Partial, SearchError> {
    meta_partial_cut(index, spec, &KnnCuts::default())
}

/// [`meta_partial`] on one segment of an index of several, with the [`KnnCuts`] of `spec` over every segment.
pub fn meta_partial_cut(
    index: &MemIndex,
    spec: &Document,
    cuts: &KnnCuts,
) -> Result<facet::Partial, SearchError> {
    count_total(spec)?;
    match collector(index, spec)? {
        Some(mut c) => {
            if let Some(op) = c.operator.as_deref_mut() {
                with_cuts(op, cuts);
            }
            c.partial(index)
        }
        None => {
            Ok(facet::Partial { matched: run_cut(index, spec, cuts)?.len(), ..Default::default() })
        }
    }
}

/// The document of [`meta`] from the counts of every segment added up (`index`, any segment,
/// reads the query again).
pub fn meta_finish(
    index: &MemIndex,
    spec: &Document,
    partial: &facet::Partial,
) -> Result<Document, SearchError> {
    let mut out = count_document(count_total(spec)?, partial.matched);
    if let Some(c) = collector(index, spec)? {
        out.push("facet", c.finish(partial));
    }
    Ok(out)
}

/// The `facet` collector of `spec`, if it has one (measured: never beside an operator).
fn collector(index: &MemIndex, spec: &Document) -> Result<Option<facet::Collector>, SearchError> {
    let Some(v) = spec.get("facet") else { return Ok(None) };
    if spec.iter().any(|(k, _)| is_operator(k)) {
        return Err(SearchError(
            "Top-level operator is not allowed to be used with collector".to_owned(),
        ));
    }
    if let Some((k, _)) = spec.iter().find(|(k, _)| *k != "facet" && !STAGE_OPTIONS.contains(k)) {
        return Err(SearchError(format!("unrecognized field \"{k}\"")));
    }
    facet::parse(index, v).map(Some)
}

/// Whether `count.type` of `spec` asks for `total` rather than `lowerBound`.
pub fn count_total(spec: &Document) -> Result<bool, SearchError> {
    match spec.get("count") {
        None => Ok(false),
        Some(Value::Document(c)) => match c.get("type") {
            None => Ok(false),
            Some(Value::String(t)) if t == "lowerBound" => Ok(false),
            Some(Value::String(t)) if t == "total" => Ok(true),
            Some(_) => Err(shape("count.type", "must be one of [lowerBound, total]")),
        },
        Some(_) => Err(shape("count", "must be a document")),
    }
}

/// The `$searchMeta` document of `n` selected documents.
pub fn count_document(total: bool, n: usize) -> Document {
    let n = i64::try_from(n).unwrap_or(i64::MAX);
    let name = if total { "total" } else { "lowerBound" };
    Document::new().with("count", Document::new().with(name, n))
}

/// The error of `returnStoredSource: true` in `$vectorSearch` on an index without `storedSource`
/// (the reference search server 1.70.6, 026 T203).
pub(crate) const VECTOR_STORED_SOURCE_MISSING: &str =
    "storedSource is not configured for this index.";

/// The error of `returnStoredSource: true` in `$search` on an index without `storedSource`
/// (measured): [`VECTOR_STORED_SOURCE_MISSING`] and the sentence about `returnScope`.
pub(crate) const STORED_SOURCE_MISSING: &str = "storedSource is not configured for this index. \
     For queries on 'embeddedDocument' fields with 'storedSource', the 'returnScope' option must \
     be populated";

fn parse_root(index: &MemIndex, spec: &Document) -> Result<Operator, SearchError> {
    // The reference search server's check, which `$searchMeta` reaches (the reference server checks it first for `$search`).
    if spec.get("scoreDetails").is_some_and(|v| !matches!(v, Value::Boolean(_))) {
        return Err(shape("scoreDetails", "must be a boolean"));
    }
    if let Some(v) = spec.get("highlight") {
        highlight::parse(index, v)?;
    }
    // Measured: an index without `storedSource` refuses `returnStoredSource: true`.
    if matches!(spec.get("returnStoredSource"), Some(Value::Boolean(true)))
        && index.definition().stored_source == crate::definition::StoredSource::None
    {
        return Err(SearchError(STORED_SOURCE_MISSING.to_owned()));
    }
    let op = match collector(index, spec)? {
        Some(c) => c.operator.map_or(Operator::All, |op| *op),
        None => parse_at(index, spec, "")?,
    };
    clauses::check(index, &op)?;
    Ok(op)
}

/// The operator of `spec`, at `at` of the query (empty at its root).
fn parse_at(index: &MemIndex, spec: &Document, at: &str) -> Result<Operator, SearchError> {
    let ops: Vec<(&str, &Value)> = spec.iter().filter(|(k, _)| is_operator(k)).collect();
    match ops.as_slice() {
        [] => Err(SearchError(format!(
            "Query should contain either an operator [{}] or a collector [facet]",
            OPERATORS.join(", ")
        ))),
        [(name, v)] if at.is_empty() => parse(index, name, v, name),
        [(name, v)] => parse(index, name, v, &format!("{at}.{name}")),
        _ => Err(SearchError(format!("at most one of [{}] may be present", OPERATORS.join(", ")))),
    }
    .and_then(|op| {
        match spec.iter().find(|(k, _)| !is_operator(k) && !STAGE_OPTIONS.contains(k)) {
            Some((k, _)) => Err(SearchError(format!("unrecognized field \"{k}\""))),
            None => Ok(op),
        }
    })
}

/// Whether `key` names an operator: one of the reference's or TeselaDB's `sparse`, an extension its list of
/// operators leaves out (026 FR-095).
fn is_operator(key: &str) -> bool {
    OPERATORS.contains(&key) || key == sparse::SPARSE
}

/// Operator `name` with argument `v` at `path` of the query.
fn parse(index: &MemIndex, name: &str, v: &Value, path: &str) -> Result<Operator, SearchError> {
    let Value::Document(d) = v else { return Err(shape(path, "must be a document")) };
    match name {
        "text" => parse_text(index, d, path, FuzzyOf::Text),
        "phrase" => parse_phrase(index, d, path),
        "exists" => parse_exists(d, path),
        "wildcard" | "regex" => pattern::parse(index, name, d, path),
        "compound" => parse_compound(index, d, path),
        "equals" => values::parse_equals(d, path),
        "term" | "search" => parse_term(index, d, path),
        "knnBeta" => knn::parse(index, d, path),
        "vectorSearch" => knn::parse_vector_search(index, d, path),
        sparse::SPARSE => sparse::parse(index, d, path),
        "hasRoot" => match d.get("operator") {
            Some(Value::Document(o)) => Ok(Operator::HasRoot(o.clone())),
            Some(_) => Err(shape(&format!("{path}.operator"), "must be a document")),
            None => Err(shape(&format!("{path}.operator"), "is required")),
        },
        "hasAncestor" => parse_has_ancestor(d, path),
        "span" => span::parse(d, path),
        "queryString" => query_string::parse(index, d, path),
        "moreLikeThis" => more_like::parse(index, d, path),
        "embeddedDocument" => embedded::parse(d, path),
        "autocomplete" => autocomplete::parse(d, path),
        "geoWithin" => geo::parse_within(d, path),
        "geoShape" => geo::parse_shape(d, path),
        "in" => values::parse_in(d, path),
        "range" => values::parse_range(d, path),
        "near" => values::parse_near(d, path),
        other => {
            Err(SearchError(format!("\"{other}\" is not supported by this node's search engine")))
        }
    }
}

/// `hasAncestor` with its options `d` at `path` of the query (measured 02-11-2026,
/// `scratchpad/lane3k/m10.js`).
fn parse_has_ancestor(d: &Document, path: &str) -> Result<Operator, SearchError> {
    if let Some((k, _)) = d.iter().find(|(k, _)| !["ancestorPath", "operator", "score"].contains(k))
    {
        return Err(SearchError(format!("\"{path}\" unrecognized field \"{k}\"")));
    }
    let at = |f: &str| format!("{path}.{f}");
    let ancestor = match d.get("ancestorPath") {
        Some(Value::String(p)) => p.clone(),
        Some(_) => return Err(shape(&at("ancestorPath"), "must be a string")),
        None => return Err(shape(&at("ancestorPath"), "is required")),
    };
    let operator = match d.get("operator") {
        Some(Value::Document(o)) => o.clone(),
        Some(_) => return Err(shape(&at("operator"), "must be a document")),
        None => return Err(shape(&at("operator"), "is required")),
    };
    let score = parse_score(d.get("score"), &at("score"))?;
    Ok(Operator::HasAncestor { path: ancestor, operator, score, at: path.to_owned() })
}

fn parse_text(
    index: &MemIndex,
    d: &Document,
    path: &str,
    of: FuzzyOf,
) -> Result<Operator, SearchError> {
    if let Some((k, _)) = d.iter().find(|(k, _)| {
        !["query", "path", "score", "synonyms", "fuzzy", "matchCriteria"].contains(k)
    }) {
        return Err(SearchError(format!("\"{path}\" unrecognized field \"{k}\"")));
    }
    let at = |f: &str| format!("{path}.{f}");
    let query = queries(d, &at("query"))?;
    let paths = match d.get("path") {
        None => return Err(shape(&at("path"), "is required")),
        Some(p) => paths(index, p, &at("path"))?,
    };
    let fuzzy = parse_fuzzy(d.get("fuzzy"), &at("fuzzy"), of)?;
    let all = match d.get("matchCriteria") {
        None => false,
        Some(Value::String(m)) if m == "any" => false,
        Some(Value::String(m)) if m == "all" => true,
        Some(Value::String(_)) => {
            return Err(shape(&at("matchCriteria"), "must be one of [all, any]"));
        }
        Some(_) => return Err(shape(&at("matchCriteria"), "must be a string")),
    };
    let score = parse_score(d.get("score"), &at("score"))?;
    for p in &paths {
        let mut tokens = 0;
        for q in &query {
            tokens += index.analyze(index.query_analyzer(p), q)?.len();
        }
        if tokens > MAX_CLAUSES {
            return Err(too_many_clauses());
        }
    }
    if let Some(mapping) = synonym_mapping(index, d, path)? {
        if fuzzy.is_some() {
            return Err(shape(path, "at most one of [fuzzy, synonyms] may be present"));
        }
        let criteria = d.get("matchCriteria").map(|_| all);
        return Ok(Operator::Synonyms(synonyms::Synonyms {
            query,
            paths,
            mapping,
            phrase: None,
            criteria,
            score,
        }));
    }
    let text = Operator::Text { query, paths, fuzzy, score };
    Ok(if all { Operator::AllTerms(Box::new(text)) } else { text })
}

/// The synonym mapping `d` names in `synonyms`, checked against the definition.
fn synonym_mapping(
    index: &MemIndex,
    d: &Document,
    path: &str,
) -> Result<Option<String>, SearchError> {
    match d.get("synonyms") {
        None => Ok(None),
        Some(Value::String(name)) => {
            if index.definition().synonyms.iter().any(|s| &s.name == name) {
                Ok(Some(name.clone()))
            } else {
                Err(SearchError(format!("unknown synonym mapping name \"{name}\"")))
            }
        }
        Some(_) => Err(shape(&format!("{path}.synonyms"), "must be a string")),
    }
}

/// The operators whose `fuzzy` option takes the bounds of `text` (`autocomplete` too) or of the
/// deprecated `term` (measured on the reference search server 1.70.6, `scratchpad/lane3p/m57.js` to `m59.js`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum FuzzyOf {
    /// `text` and `autocomplete`: `maxEdits` 1 or 2, `maxExpansions` from 1 to 1 000.
    Text,
    /// `term`: `maxEdits` from 0 to 2, any positive `maxExpansions`.
    Term,
}

/// The largest `maxExpansions` of `text` and `autocomplete`.
const MAX_EXPANSIONS: i64 = 1000;

/// The `fuzzy` option of `text`, `term` and `autocomplete`: the reference search library's defaults of `FuzzyQuery` as
/// the reference search server uses them (two edits, no prefix, 50 expansions), within the bounds of `of`.
pub(super) fn parse_fuzzy(
    v: Option<&Value>,
    at: &str,
    of: FuzzyOf,
) -> Result<Option<Fuzzy>, SearchError> {
    let Some(v) = v else { return Ok(None) };
    let Value::Document(d) = v else { return Err(shape(at, "must be a document")) };
    let int = |k: &str, default: i64| {
        let field = format!("{at}.{k}");
        match d.get(k) {
            None => Ok(default),
            Some(v) => match number(v) {
                None => Err(shape(&field, "must be a integer")),
                Some(f) if f.fract() != 0.0 => Err(shape(&field, "must be an integer")),
                Some(f) => Ok(f as i64),
            },
        }
    };
    let max_edits = int("maxEdits", 2)?;
    let prefix_length = int("prefixLength", 0)?;
    let max_expansions = int("maxExpansions", 50)?;
    let field = |k: &str| format!("{at}.{k}");
    match of {
        FuzzyOf::Text if !(1..=2).contains(&max_edits) => {
            return Err(shape(&field("maxEdits"), "must be either 1 or 2"));
        }
        FuzzyOf::Term if !(0..=2).contains(&max_edits) => {
            return Err(shape(&field("maxEdits"), "must be within bounds [0..2]"));
        }
        _ => {}
    }
    if prefix_length < 0 {
        return Err(shape(&field("prefixLength"), "cannot be negative"));
    }
    match of {
        FuzzyOf::Text if !(1..=MAX_EXPANSIONS).contains(&max_expansions) => {
            return Err(shape(&field("maxExpansions"), "must be within bounds [1..1000]"));
        }
        FuzzyOf::Term if max_expansions < 1 => {
            return Err(shape(&field("maxExpansions"), "must be positive"));
        }
        _ => {}
    }
    Ok(Some(Fuzzy {
        max_edits: u8::try_from(max_edits).unwrap_or(2),
        prefix_length: usize::try_from(prefix_length).unwrap_or(0),
        max_expansions: usize::try_from(max_expansions).unwrap_or(1),
    }))
}

/// `term` (deprecated): `text` without synonyms, or a pattern with `prefix`, `wildcard` or
/// `regex` (measured: a constant score of 1, as `wildcard` and `regex` score).
fn parse_term(index: &MemIndex, d: &Document, path: &str) -> Result<Operator, SearchError> {
    const OPTIONS: [&str; 7] = ["query", "path", "prefix", "wildcard", "regex", "fuzzy", "score"];
    if let Some((k, _)) = d.iter().find(|(k, _)| !OPTIONS.contains(k)) {
        return Err(SearchError(format!("\"{path}\" unrecognized field \"{k}\"")));
    }
    let on = |k: &str| matches!(d.get(k), Some(Value::Boolean(true)));
    let kind = if on("regex") {
        "regex"
    } else if on("wildcard") || on("prefix") {
        "wildcard"
    } else {
        let mut text = Document::new();
        for (k, v) in d.iter().filter(|(k, _)| !["prefix", "wildcard", "regex"].contains(k)) {
            text.push(k, v.clone());
        }
        return parse_text(index, &text, path, FuzzyOf::Term);
    };
    let escape = |q: &str| -> String {
        let mut out: String = q
            .chars()
            .flat_map(|c| if matches!(c, '*' | '?' | '\\') { vec!['\\', c] } else { vec![c] })
            .collect();
        out.push('*');
        out
    };
    let prefix = kind == "wildcard" && !on("wildcard");
    let query = match d.get("query") {
        Some(Value::String(q)) if prefix => Value::from(escape(q)),
        Some(Value::Array(items)) if prefix => Value::Array(
            items
                .iter()
                .map(|i| match i {
                    Value::String(q) => Value::from(escape(q)),
                    other => other.clone(),
                })
                .collect(),
        ),
        Some(q) => q.clone(),
        None => return Err(shape(&format!("{path}.query"), "is required")),
    };
    let mut p = Document::new().with("query", query).with("allowAnalyzedField", true);
    for k in ["path", "score"] {
        if let Some(v) = d.get(k) {
            p.push(k, v.clone());
        }
    }
    pattern::parse(index, kind, &p, path)
}

/// The `query` option of `text` and `phrase`: a string or an array of strings.
fn queries(d: &Document, at: &str) -> Result<Vec<String>, SearchError> {
    match d.get("query") {
        None => Err(shape(at, "is required")),
        Some(Value::String(s)) => Ok(vec![s.clone()]),
        Some(Value::Array(items)) => items
            .iter()
            .map(|i| match i {
                Value::String(s) => Ok(s.clone()),
                _ => Err(shape(at, "must be a string")),
            })
            .collect(),
        Some(_) => Err(shape(at, "must be a string")),
    }
}

fn parse_exists(d: &Document, path: &str) -> Result<Operator, SearchError> {
    if let Some((k, _)) = d.iter().find(|(k, _)| *k != "path" && *k != "score") {
        return Err(SearchError(format!("\"{path}\" unrecognized field \"{k}\"")));
    }
    let at = format!("{path}.path");
    match d.get("path") {
        None => Err(shape(&at, "is required")),
        Some(Value::String(p)) => Ok(Operator::Exists {
            path: p.clone(),
            score: parse_score(d.get("score"), &format!("{path}.score"))?,
        }),
        Some(_) => Err(shape(&at, "must be a string")),
    }
}

fn parse_phrase(index: &MemIndex, d: &Document, path: &str) -> Result<Operator, SearchError> {
    const OPTIONS: [&str; 5] = ["query", "path", "slop", "score", "synonyms"];
    if let Some((k, _)) = d.iter().find(|(k, _)| !OPTIONS.contains(k)) {
        return Err(SearchError(format!("\"{path}\" unrecognized field \"{k}\"")));
    }
    let at = |f: &str| format!("{path}.{f}");
    let query = queries(d, &at("query"))?;
    let paths = match d.get("path") {
        None => return Err(shape(&at("path"), "is required")),
        Some(p) => paths(index, p, &at("path"))?,
    };
    let slop = match d.get("slop") {
        None => 0,
        Some(v) => match number(v) {
            Some(n) if n < 0.0 => return Err(shape(&at("slop"), "cannot be negative")),
            Some(n) => n as u32,
            None => return Err(shape(&at("slop"), "must be a number")),
        },
    };
    let score = parse_score(d.get("score"), &at("score"))?;
    if let Some(mapping) = synonym_mapping(index, d, path)? {
        let phrase = Some(slop);
        return Ok(Operator::Synonyms(synonyms::Synonyms {
            query,
            paths,
            mapping,
            phrase,
            criteria: None,
            score,
        }));
    }
    Ok(Operator::Phrase { query, paths, slop, score })
}

/// The indexed paths a `path` option names: a string, `{wildcard}` or an array of them.
fn paths(index: &MemIndex, v: &Value, at: &str) -> Result<Vec<String>, SearchError> {
    match v {
        Value::String(s) => Ok(vec![s.clone()]),
        Value::Document(d) => match d.get("wildcard") {
            Some(Value::String(w)) => Ok(index.paths(w)),
            _ => Err(shape(at, "must be a string, document or array")),
        },
        Value::Array(items) => {
            let mut out = Vec::new();
            for i in items {
                for p in paths(index, i, at)? {
                    if !out.contains(&p) {
                        out.push(p);
                    }
                }
            }
            Ok(out)
        }
        _ => Err(shape(at, "must be a string, document or array")),
    }
}

fn number(v: &Value) -> Option<f32> {
    match v {
        Value::Int32(n) => Some(*n as f32),
        Value::Int64(n) => Some(*n as f32),
        Value::Double(f) => Some(*f as f32),
        _ => None,
    }
}

fn parse_score(v: Option<&Value>, at: &str) -> Result<Score, SearchError> {
    let Some(v) = v else { return Ok(Score::Plain) };
    let Value::Document(d) = v else { return Err(shape(at, "must be a document")) };
    let kinds: Vec<&str> = d
        .iter()
        .map(|(k, _)| k)
        .filter(|k| ["boost", "constant", "function"].contains(k))
        .collect();
    if kinds.len() > 1 {
        return Err(shape(at, "only one of [boost, constant, function] may be present"));
    }
    let value = |k: &str| -> Result<Option<f32>, SearchError> {
        match d.get(k) {
            Some(Value::Document(o)) => match o.get("value") {
                Some(n) => number(n)
                    .map(Some)
                    .ok_or_else(|| shape(&format!("{at}.{k}.value"), "must be a number")),
                None => Ok(None),
            },
            Some(_) => Err(shape(&format!("{at}.{k}"), "must be a document")),
            None => Ok(None),
        }
    };
    match kinds.first() {
        Some(&"function") => {
            let f = d.get("function").expect("one of the keys");
            Ok(Score::Function(function::parse(f, &format!("{at}.function"))?))
        }
        Some(&"constant") => Ok(Score::Constant(value("constant")?.unwrap_or(1.0))),
        Some(&"boost") => match value("boost")? {
            Some(b) => Ok(Score::Boost(b)),
            None => match d.get("boost") {
                Some(Value::Document(o)) => match o.get("path") {
                    Some(Value::String(p)) => Ok(Score::BoostPath(p.clone())),
                    _ => Err(shape(&format!("{at}.boost"), "must have one of [path, value]")),
                },
                _ => Err(shape(&format!("{at}.boost"), "must be a document")),
            },
        },
        _ => Ok(Score::Plain),
    }
}

fn clauses(
    index: &MemIndex,
    d: &Document,
    field: &str,
    path: &str,
) -> Result<Vec<Operator>, SearchError> {
    let at = format!("{path}.{field}");
    let one = |v: &Value, at: &str| -> Result<Operator, SearchError> {
        let Value::Document(o) = v else { return Err(shape(at, "must be a document")) };
        parse_root(index, o)
    };
    match d.get(field) {
        None => Ok(Vec::new()),
        Some(Value::Array(items)) => items.iter().map(|i| one(i, &at)).collect(),
        Some(v @ Value::Document(_)) => Ok(vec![one(v, &at)?]),
        Some(_) => Err(shape(&at, "must be a document")),
    }
}

/// The most clauses one of the reference search library's boolean queries takes in the reference search server: the terms of a `text`
/// query on one path, the clauses of a `compound` (measured, `scratchpad/lane3p/m60.js` to
/// `m62.js`).
const MAX_CLAUSES: usize = 1024;

/// The error of a query with more than [`MAX_CLAUSES`] clauses in one boolean query.
fn too_many_clauses() -> SearchError {
    SearchError(format!(
        "query has expanded into too many sub-queries internally: maxClauseCount is set to \
         {MAX_CLAUSES}"
    ))
}

fn parse_compound(index: &MemIndex, d: &Document, path: &str) -> Result<Operator, SearchError> {
    const CLAUSES: [&str; 4] = ["filter", "must", "mustNot", "should"];
    if let Some((k, _)) =
        d.iter().find(|(k, _)| !CLAUSES.contains(k) && *k != "minimumShouldMatch" && *k != "score")
    {
        return Err(SearchError(format!("\"{path}\" unrecognized field \"{k}\"")));
    }
    if !CLAUSES.iter().any(|c| d.get(c).is_some()) {
        return Err(shape(path, "at least one of [filter, must, mustNot, should] must be present"));
    }
    let should = clauses(index, d, "should", path)?;
    let minimum = match d.get("minimumShouldMatch") {
        None => 0,
        Some(v) => number(v).map_or(0, |n| n.max(0.0) as usize),
    };
    if minimum > should.len() {
        return Err(shape(
            path,
            "minimumShouldMatch cannot be greater than number of should clauses",
        ));
    }
    let must = clauses(index, d, "must", path)?;
    let filter = clauses(index, d, "filter", path)?;
    let must_not = clauses(index, d, "mustNot", path)?;
    if must.len() + should.len() + filter.len() + must_not.len() > MAX_CLAUSES {
        return Err(too_many_clauses());
    }
    let op = Operator::Compound { must, should, filter, must_not, minimum, weighted: false };
    // Measured: a boost weighs the clauses' terms; a constant or a function scores the whole.
    Ok(match parse_score(d.get("score"), &format!("{path}.score"))? {
        Score::Plain => op,
        Score::Boost(b) => boosted(op, b),
        other => Operator::Scored(Box::new(op), other),
    })
}

/// The value at dotted `path` of `doc`.
pub(crate) fn value_at<'a>(doc: &'a Document, path: &str) -> Option<&'a Value> {
    let mut parts = path.split('.');
    let mut cur = doc.get(parts.next()?)?;
    for part in parts {
        cur = match cur {
            Value::Document(d) => d.get(part)?,
            _ => return None,
        };
    }
    Some(cur)
}

/// The number at `path` of `doc`, 0 without one.
fn number_at(doc: Option<&Document>, path: &str) -> f32 {
    doc.and_then(|d| value_at(d, path)).and_then(number).unwrap_or(0.0)
}

fn eval(index: &MemIndex, op: &Operator) -> Result<BTreeMap<u32, f32>, SearchError> {
    match op {
        Operator::Text { query, paths, fuzzy, score } => {
            let s = match fuzzy {
                Some(f) => index.fuzzy_scores(query, paths, f, boost_of(score))?,
                None => index.text_scores(query, paths, boost_of(score))?,
            };
            rescored(index, s, score)
        }
        Operator::Exists { path, score } => {
            let found = index
                .live()
                .filter(|&doc| index.document(doc).is_some_and(|d| value_at(d, path).is_some()))
                .map(|doc| (doc, boost_of(score)))
                .collect();
            rescored(index, found, score)
        }
        Operator::Phrase { query, paths, slop, score } => {
            let s = index.phrase_scores(query, paths, *slop, boost_of(score))?;
            rescored(index, s, score)
        }
        Operator::Pattern(p) => {
            let s = p.scores(index, boost_of(p.score()))?;
            rescored(index, s, p.score())
        }
        Operator::Empty => Ok(BTreeMap::new()),
        Operator::All => Ok(index.live().map(|d| (d, 1.0)).collect()),
        Operator::AllTerms(inner) => eval_all_terms(index, inner),
        Operator::Precomputed(s) => Ok(s.clone()),
        Operator::Passed(p) => Ok(p.scores.clone()),
        Operator::HasRoot(_) => Err(outside_embedded("hasRoot")),
        Operator::HasAncestor { .. } => Err(outside_embedded("hasAncestor")),
        Operator::Geo(g) => {
            let s = g.scores(index, boost_of(g.score()))?;
            rescored(index, s, g.score())
        }
        Operator::Autocomplete(a) => {
            let s = a.scores(index, boost_of(&a.score))?;
            rescored(index, s, &a.score)
        }
        Operator::Embedded(e) => {
            let s = e.scores(index, boost_of(&e.score))?;
            rescored(index, s, &e.score)
        }
        Operator::Scored(op, score) => {
            let mut s = eval(index, op)?;
            if let Score::Boost(b) = score {
                s.values_mut().for_each(|v| *v *= b);
            }
            rescored(index, s, score)
        }
        Operator::TermRange { path, lower, upper, score } => {
            let inside = |t: &str| {
                lower.as_ref().is_none_or(|(l, incl)| t > l.as_str() || (*incl && t == l))
                    && upper.as_ref().is_none_or(|(u, incl)| t < u.as_str() || (*incl && t == u))
            };
            let boost = boost_of(score);
            let s = index.matching_terms(path, inside).into_iter().map(|d| (d, boost)).collect();
            rescored(index, s, score)
        }
        Operator::Synonyms(sy) => {
            let s = sy.scores(index, boost_of(&sy.score))?;
            rescored(index, s, &sy.score)
        }
        Operator::Span(sp, score) => {
            let s = sp.scores(index, boost_of(score))?;
            rescored(index, s, score)
        }
        Operator::Knn(k) => {
            let s = k.scores(index, boost_of(&k.score))?;
            rescored(index, s, &k.score)
        }
        Operator::Sparse(sp) => {
            let s = sp.scores(index, boost_of(&sp.score));
            rescored(index, s, &sp.score)
        }
        Operator::Values(v) => {
            let s = values::scores(index, v, boost_of(v.score()));
            rescored(index, s, v.score())
        }
        Operator::Compound { must, should, filter, must_not, minimum, .. } => {
            eval_compound(index, must, should, filter, must_not, *minimum)
        }
    }
}

/// [`Operator::AllTerms`]: the scores of each query string on each path, in the order `text`
/// adds them, kept in the documents that have every term of the string (or, with `fuzzy`, a
/// term near each).
fn eval_all_terms(index: &MemIndex, op: &Operator) -> Result<BTreeMap<u32, f32>, SearchError> {
    let Operator::Text { query, paths, fuzzy, score } = op else { return eval(index, op) };
    let mut out: BTreeMap<u32, f32> = BTreeMap::new();
    for p in paths {
        for q in query {
            let unit = Operator::Text {
                query: vec![q.clone()],
                paths: vec![p.clone()],
                fuzzy: fuzzy.clone(),
                score: score.clone(),
            };
            let tokens = index.query_terms(p, q)?;
            let docs_of = |t: &str| -> Vec<u32> {
                let terms: Vec<String> = match fuzzy {
                    Some(f) => index.fuzzy_terms(p, t, f).into_iter().map(|(t, _)| t).collect(),
                    None => vec![t.to_owned()],
                };
                terms.iter().filter_map(|t| index.positions(p, t)).flat_map(|d| d.docs()).collect()
            };
            let lists: Vec<Vec<u32>> = tokens.iter().map(|t| docs_of(t)).collect();
            for (doc, s) in eval(index, &unit)? {
                if lists.iter().all(|l| l.contains(&doc)) {
                    *out.entry(doc).or_insert(0.0) += s;
                }
            }
        }
    }
    Ok(out)
}

/// The error of `hasRoot` or `hasAncestor` (`name`) outside `embeddedDocument`.
fn outside_embedded(name: &str) -> SearchError {
    SearchError(format!(
        "{name} operator requires embeddedDocument.path, hasAncestor.ancestorPath, or \
         returnScope.path to be set."
    ))
}

/// `op` with `b` times the weight of its scores.
fn boosted(op: Operator, b: f32) -> Operator {
    let scaled = |score: Score| match score {
        Score::Plain => Score::Boost(b),
        Score::Boost(x) => Score::Boost(x * b),
        Score::Constant(c) => Score::Constant(c * b),
        other => other,
    };
    match op {
        Operator::Text { query, paths, fuzzy, score } => {
            Operator::Text { query, paths, fuzzy, score: scaled(score) }
        }
        Operator::Phrase { query, paths, slop, score } => {
            Operator::Phrase { query, paths, slop, score: scaled(score) }
        }
        Operator::Exists { path, score } => Operator::Exists { path, score: scaled(score) },
        Operator::Synonyms(sy) => {
            Operator::Synonyms(synonyms::Synonyms { score: scaled(sy.score), ..sy })
        }
        Operator::Compound { must, should, filter, must_not, minimum, weighted } => {
            Operator::Compound {
                must: must.into_iter().map(|o| boosted(o, b)).collect(),
                should: should.into_iter().map(|o| boosted(o, b)).collect(),
                filter,
                must_not,
                minimum,
                weighted: weighted || b != 1.0,
            }
        }
        other if b == 1.0 => other,
        other => Operator::Scored(Box::new(other), Score::Boost(b)),
    }
}

/// The factor `score` puts in a term's weight.
fn boost_of(score: &Score) -> f32 {
    if let Score::Boost(b) = score { *b } else { 1.0 }
}

/// The scores after `score`'s constant, field boost or function.
fn rescored(
    index: &MemIndex,
    mut s: BTreeMap<u32, f32>,
    score: &Score,
) -> Result<BTreeMap<u32, f32>, SearchError> {
    match score {
        Score::Constant(c) => s.values_mut().for_each(|v| *v = *c),
        Score::BoostPath(p) => {
            for (doc, v) in s.iter_mut() {
                *v *= number_at(index.document(*doc), p);
            }
        }
        Score::Function(f) => {
            f.check(index.definition())?;
            for (doc, v) in s.iter_mut() {
                *v = f.score(*v, index.document(*doc));
            }
        }
        Score::Plain | Score::Boost(_) => {}
    }
    Ok(s)
}

fn eval_compound(
    index: &MemIndex,
    must: &[Operator],
    should: &[Operator],
    filter: &[Operator],
    must_not: &[Operator],
    minimum: usize,
) -> Result<BTreeMap<u32, f32>, SearchError> {
    let must: Vec<_> = must.iter().map(|o| eval(index, o)).collect::<Result<_, _>>()?;
    let should: Vec<_> = should.iter().map(|o| eval(index, o)).collect::<Result<_, _>>()?;
    let filter: Vec<_> = filter.iter().map(|o| eval(index, o)).collect::<Result<_, _>>()?;
    let excluded: Vec<_> = must_not.iter().map(|o| eval(index, o)).collect::<Result<_, _>>()?;
    // Without a clause that selects, `should` alone selects, and `mustNot` alone keeps the rest.
    let required =
        minimum.max(usize::from(must.is_empty() && filter.is_empty() && !should.is_empty()));
    let mut out = BTreeMap::new();
    for doc in index.live() {
        if excluded.iter().any(|e| e.contains_key(&doc)) {
            continue;
        }
        if !must.iter().chain(filter.iter()).all(|m| m.contains_key(&doc)) {
            continue;
        }
        let matched = should.iter().filter(|s| s.contains_key(&doc)).count();
        if matched < required {
            continue;
        }
        // In doubles, as the reference search library's boolean queries add (measured: 1 024 `should` clauses give
        // the reference search server's 269.5703125, and 269.56622 added in 32 bits).
        let mut score = 0.0f64;
        for clause in must.iter().chain(should.iter()) {
            if let Some(s) = clause.get(&doc) {
                score += f64::from(*s);
            }
        }
        out.insert(doc, score as f32);
    }
    Ok(out)
}

mod autocomplete;
mod clauses;
mod describe;
mod embedded;
pub(crate) use embedded::element_stats;
pub(crate) use knn::{best_passage, first_vector_query};
mod explain;
pub mod facet;
mod function;
mod geo;
mod highlight;
mod knn;
mod more_like;
mod pattern;
mod query_string;
mod query_texts;
pub use query_texts::{OperatorText, query_texts, with_query_vectors};
mod sparse;
pub use sparse::{SparseQuery, sparse_queries, with_query_weights};
mod sloppy;
mod span;
mod synonyms;
pub(crate) mod values;

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod explain_more_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod geo_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod m10_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod pattern_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod query_texts_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod similarity_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod synonyms_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod values_tests;
