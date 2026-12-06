//! `semantic-search` and `hybrid-search` (026 FR-100, 019 `mcp-server.md`): one `aggregate` each, with the stages the
//! table functions `vector_search()` and `hybrid_search()` run (026 `contracts/sql-vector.md`). `semantic-search` is
//! `$vectorSearch` with the text of the query on the field the index embeds, each document with its score and its
//! passage; `hybrid-search` fuses that search with the first k of `$search` over every field of the text index, by
//! `$rankFusion` (`rrf`, the default) or by `$scoreFusion` with `minMaxScaler` (`score`), each document with its
//! fused score. The node checks `find` on the collection (026 FR-107).

use teseladb_bson::{Document, Value as Bson};
use teseladb_json::{Object, Value};
use teseladb_rest::api::Executor;

use super::{Ctx, Failure, Output, arg_doc, arg_str, int, obj};

/// The candidates of the approximate search a row, when the call does not give them (`vector_search()`'s).
const CANDIDATES_PER_ROW: i64 = 10;
/// The most candidates `$vectorSearch` takes.
const MAX_CANDIDATES: i64 = 10_000;
/// `type` of a vector search index in `$listSearchIndexes`.
const VECTOR_SEARCH: &str = "vectorSearch";
/// `type` of the field an `autoEmbed` index embeds.
const AUTO_EMBED: &str = "autoEmbed";
/// `type` of a field of vectors.
const VECTOR: &str = "vector";
/// `method` of `hybrid-search` that fuses by the scores.
const METHOD_SCORE: &str = "score";
/// The names of the two input pipelines of the fusion.
const VECTOR_PIPELINE: &str = "vector";
const TEXT_PIPELINE: &str = "text";
/// The field each document of the tools carries its score in.
const SCORE_FIELD: &str = "score";
/// The field each document of `semantic-search` carries its best passage in.
const PASSAGE_FIELD: &str = "passage";

/// A whole argument of one or more, or the error that names it.
fn count_arg(args: &Object, name: &str) -> Result<Option<i64>, Failure> {
    match args.get(name).map(|v| v.as_i64()) {
        None => Ok(None),
        Some(Some(n)) if n >= 1 => Ok(Some(n)),
        Some(_) => Err(format!("{name} is a whole number of one or more")),
    }
}

/// The candidates of the approximate search of `limit` rows: those given, or ten times the rows, within
/// [`MAX_CANDIDATES`], and never fewer than the rows.
fn candidates(limit: i64, given: Option<i64>) -> i64 {
    let n = given.unwrap_or(limit.saturating_mul(CANDIDATES_PER_ROW));
    n.clamp(limit.min(MAX_CANDIDATES), MAX_CANDIDATES).max(limit)
}

/// What one `$vectorSearch` looks for.
struct VectorAsk<'a> {
    index: &'a str,
    path: String,
    query: &'a str,
    limit: i64,
    filter: Option<Document>,
    num_candidates: Option<i64>,
    exact: bool,
}

/// The spec of `$vectorSearch` for `ask`, field by field as `vector_search()` writes it.
fn vector_spec(ask: VectorAsk<'_>) -> Document {
    let mut spec = Document::new()
        .with("index", ask.index)
        .with("path", ask.path)
        .with("limit", ask.limit)
        .with("query", Document::new().with("text", ask.query));
    spec = match ask.exact {
        true => spec.with("exact", true),
        false => spec.with("numCandidates", candidates(ask.limit, ask.num_candidates)),
    };
    match ask.filter {
        Some(filter) => spec.with("filter", filter),
        None => spec,
    }
}

/// The field the vector search index `index` of `coll` embeds from the text (its `autoEmbed` field), or its field of
/// vectors when it has no such field.
fn vector_path<E: Executor + ?Sized>(
    c: &mut Ctx<'_, E>,
    db: &str,
    coll: &str,
    index: &str,
) -> Result<String, Failure> {
    let stage = Document::new().with("$listSearchIndexes", Document::new().with("name", index));
    let command = Document::new()
        .with("aggregate", coll)
        .with("pipeline", vec![Bson::Document(stage)])
        .with("cursor", Document::new());
    let reply = c.run(db, command, true)?;
    let found = c.drain(db, reply, usize::MAX)?;
    let entry = found.iter().find(|e| {
        e.get("name") == Some(&Bson::from(index))
            && e.get("type") == Some(&Bson::from(VECTOR_SEARCH))
    });
    let fields = entry
        .and_then(|e| e.get("latestDefinition"))
        .and_then(Bson::as_document)
        .and_then(|d| match d.get("fields") {
            Some(Bson::Array(f)) => Some(f.clone()),
            _ => None,
        })
        .ok_or_else(|| format!("no vector search index {index} on \"{db}.{coll}\""))?;
    let path_of = |kind: &str| {
        fields.iter().filter_map(Bson::as_document).find_map(|f| {
            match (f.get("type"), f.get("path")) {
                (Some(Bson::String(t)), Some(Bson::String(p))) if t == kind => Some(p.clone()),
                _ => None,
            }
        })
    };
    path_of(AUTO_EMBED).or_else(|| path_of(VECTOR)).ok_or_else(|| {
        format!("the vector search index {index} on \"{db}.{coll}\" has no field to search")
    })
}

/// Runs `pipeline` on `coll` and answers with its documents within the call's limits.
fn answer<E: Executor + ?Sized>(
    c: &mut Ctx<'_, E>,
    db: &str,
    coll: &str,
    pipeline: Vec<Document>,
    bytes: Option<i64>,
) -> Result<Output, Failure> {
    let stages: Vec<Bson> = pipeline.into_iter().map(Bson::Document).collect();
    let command = Document::new()
        .with("aggregate", coll)
        .with("pipeline", stages)
        .with("cursor", Document::new());
    let reply = c.run(db, command, true)?;
    let docs = c.drain(db, reply, c.limits.max_documents as usize)?;
    let (kept, text, applied) = c.limit(&docs, bytes);
    let summary = format!(
        "The search on \"{db}.{coll}\" found {} documents. Returning {} documents.",
        docs.len(),
        kept.len()
    );
    let structured = obj(vec![
        ("documents", Value::Array(kept)),
        ("count", int(docs.len() as i64)),
        ("appliedLimits", Value::Array(applied)),
    ]);
    Ok(Output { summary, data: Some(text), structured, export: None })
}

/// The rows asked for, one or more.
fn limit_arg(args: &Object) -> Result<i64, Failure> {
    count_arg(args, "limit")?.ok_or_else(|| "limit is required".to_owned())
}

/// `semantic-search`: `$vectorSearch` with the text of `query` on index `index`.
pub(super) fn semantic<E: Executor + ?Sized>(
    c: &mut Ctx<'_, E>,
    db: &str,
    coll: &str,
    args: &Object,
    bytes: Option<i64>,
) -> Result<Output, Failure> {
    let limit = limit_arg(args)?;
    let num_candidates = count_arg(args, "numCandidates")?;
    let filter = match args.get("filter") {
        Some(_) => Some(arg_doc(args, "filter")?),
        None => None,
    };
    let exact = args.get("exact").and_then(Value::as_bool).unwrap_or(false);
    let index = arg_str(args, "index");
    let path = vector_path(c, db, coll, index)?;
    let ask = VectorAsk {
        index,
        path,
        query: arg_str(args, "query"),
        limit,
        filter,
        num_candidates,
        exact,
    };
    let meta = |name: &str| Document::new().with("$meta", name);
    let add = Document::new()
        .with(SCORE_FIELD, meta("vectorSearchScore"))
        .with(PASSAGE_FIELD, meta("vectorSearchPassage"));
    let pipeline = vec![
        Document::new().with("$vectorSearch", vector_spec(ask)),
        Document::new().with("$addFields", add),
    ];
    answer(c, db, coll, pipeline, bytes)
}

/// `hybrid-search`: the fusion of `$vectorSearch` on `vectorIndex` and the first k of `$search` on `textIndex`.
pub(super) fn hybrid<E: Executor + ?Sized>(
    c: &mut Ctx<'_, E>,
    db: &str,
    coll: &str,
    args: &Object,
    bytes: Option<i64>,
) -> Result<Output, Failure> {
    let limit = limit_arg(args)?;
    let query = arg_str(args, "query");
    let index = arg_str(args, "vectorIndex");
    let path = vector_path(c, db, coll, index)?;
    let ask =
        VectorAsk { index, path, query, limit, filter: None, num_candidates: None, exact: false };
    let vector = vec![Bson::Document(Document::new().with("$vectorSearch", vector_spec(ask)))];
    let every = Document::new().with("wildcard", "*");
    let text = Document::new().with("query", query).with("path", every);
    let search = Document::new().with("index", arg_str(args, "textIndex")).with("text", text);
    let text = vec![
        Bson::Document(Document::new().with("$search", search)),
        Bson::Document(Document::new().with("$limit", limit)),
    ];
    let pipelines = Document::new().with(VECTOR_PIPELINE, vector).with(TEXT_PIPELINE, text);
    let by_score = args.get("method").and_then(Value::as_str) == Some(METHOD_SCORE);
    let (stage, input) = match by_score {
        true => (
            "$scoreFusion",
            Document::new().with("pipelines", pipelines).with("normalization", "minMaxScaler"),
        ),
        false => ("$rankFusion", Document::new().with("pipelines", pipelines)),
    };
    let pipeline = vec![
        Document::new().with(stage, Document::new().with("input", input)),
        Document::new().with("$limit", limit),
        Document::new().with(
            "$addFields",
            Document::new().with(SCORE_FIELD, Document::new().with("$meta", "score")),
        ),
    ];
    answer(c, db, coll, pipeline, bytes)
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    /// The candidates of `vector_search()`: ten a row by default, within 10,000, never fewer than the rows.
    #[test]
    fn the_candidates_are_those_of_vector_search() {
        assert_eq!(candidates(3, None), 30);
        assert_eq!(candidates(3, Some(50)), 50);
        assert_eq!(candidates(3, Some(1)), 3);
        assert_eq!(candidates(5_000, None), 10_000);
        assert_eq!(candidates(20_000, None), 20_000);
    }
}
