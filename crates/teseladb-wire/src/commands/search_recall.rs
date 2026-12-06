//! `searchIndexRecall` (026 FR-098, `contracts/embed-index.md`), an extension: the recall of a
//! `vectorSearch` index. For each query, given as a vector or a text, or taken from a sample of the
//! index's own vectors, the share of the documents the exact search finds that the approximate
//! search finds too, both over the segments brought to the same mark, and the mean of those shares.

use teseladb_bson::{Document, Value};
use teseladb_meta::indexes::{SearchIndexEntry, SearchIndexKind};
use teseladb_search::definition::{AutoEmbedField, VectorDefinition, VectorField};
use teseladb_search::query::search::SearchError;
use teseladb_search::query::vector_search::{MAX_CANDIDATES, QueryText};
use teseladb_search::vector_indexer::RecallAsk;

use super::search_indexes::{Pick, not_found, only, split_definition, target};
use super::search_ops::{Segments, embed_text, with_index};
use super::{Backend, Ctx, args};
use crate::error::{BAD_VALUE, CommandError, UNKNOWN_ERROR};

/// The command's name.
pub const SEARCH_INDEX_RECALL: &str = teseladb_names::SEARCH_INDEX_RECALL;

const INDEX: &str = "index";
const QUERIES: &str = "queries";
const SAMPLE: &str = "sample";
const LIMIT: &str = "limit";
const NUM_CANDIDATES: &str = "numCandidates";
const PATH: &str = "path";
/// `limit` when absent.
const DEFAULT_LIMIT: i64 = 10;
/// `numCandidates` when absent: this many times `limit`.
const CANDIDATES_PER_RESULT: i64 = 20;

/// A query of the command: a vector, or a text the index's model embeds.
enum Asked {
    Vector(Vec<f32>),
    Text(String),
}

fn bad(msg: impl Into<String>) -> CommandError {
    CommandError::new(BAD_VALUE, msg.into())
}

fn query_error(e: SearchError) -> CommandError {
    CommandError::new(UNKNOWN_ERROR, e.0)
}

/// `queries` or `sample` of `cmd`, exactly one of them.
fn asked(cmd: &Document) -> Result<Result<Vec<Asked>, usize>, CommandError> {
    let queries = args::array(cmd, SEARCH_INDEX_RECALL, QUERIES)?;
    let sample = args::int(cmd, SEARCH_INDEX_RECALL, SAMPLE)?;
    match (queries, sample) {
        (Some(q), None) => {
            q.iter().enumerate().map(|(i, v)| one(i, v)).collect::<Result<_, _>>().and_then(
                |list: Vec<Asked>| match list.is_empty() {
                    true => Err(bad(format!("\"{QUERIES}\" cannot be empty"))),
                    false => Ok(Ok(list)),
                },
            )
        }
        (None, Some(n)) if (1..=MAX_CANDIDATES).contains(&n) => Ok(Err(n as usize)),
        (None, Some(_)) => {
            Err(bad(format!("\"{SAMPLE}\" must be within bounds [1..{MAX_CANDIDATES}]")))
        }
        _ => Err(bad(format!("Exactly one of {QUERIES} and {SAMPLE} must be present"))),
    }
}

/// Query `i` of `queries`: an array of numbers, or a text as `$vectorSearch`'s `query` takes it.
fn one(i: usize, v: &Value) -> Result<Asked, CommandError> {
    let wrong = || bad(format!("\"{QUERIES}[{i}]\" must be a vector or a text"));
    match v {
        Value::Array(items) => items
            .iter()
            .map(|x| match x {
                Value::Int32(n) => Some(*n as f32),
                Value::Int64(n) => Some(*n as f32),
                Value::Double(d) => Some(*d as f32),
                _ => None,
            })
            .collect::<Option<Vec<f32>>>()
            .map(Asked::Vector)
            .ok_or_else(wrong),
        Value::String(s) => Ok(Asked::Text(s.clone())),
        Value::Document(d) => match d.get("text") {
            Some(Value::String(s)) if d.len() == 1 => Ok(Asked::Text(s.clone())),
            _ => Err(wrong()),
        },
        _ => Err(wrong()),
    }
}

/// The path the recall reads: the one given, else the first automatic embedding field's for a
/// text query, else the first vector field's.
fn path_of(cmd: &Document, def: &VectorDefinition, texts: bool) -> Result<String, CommandError> {
    if let Some(p) = args::string(cmd, SEARCH_INDEX_RECALL, PATH)? {
        return Ok(p.to_owned());
    }
    let vector = def.fields.iter().find_map(|f| match f {
        VectorField::Vector { path, .. } => Some(path.clone()),
        _ => None,
    });
    let auto = def.fields.iter().find_map(|f| match f {
        VectorField::AutoEmbed(a) => Some(a.source.clone()),
        _ => None,
    });
    let path = if texts { auto.or(vector) } else { vector.or(auto) };
    Ok(path.unwrap_or_default())
}

/// `limit` and `numCandidates` of `cmd`, with their defaults.
fn sizes(cmd: &Document) -> Result<(usize, usize), CommandError> {
    let limit = args::int(cmd, SEARCH_INDEX_RECALL, LIMIT)?.unwrap_or(DEFAULT_LIMIT);
    let default = limit.saturating_mul(CANDIDATES_PER_RESULT).min(MAX_CANDIDATES);
    let candidates = args::int(cmd, SEARCH_INDEX_RECALL, NUM_CANDIDATES)?.unwrap_or(default);
    let size = |n: i64| usize::try_from(n).unwrap_or(0);
    Ok((size(limit), size(candidates)))
}

/// The vectors of `asked`, the texts embedded with the model `entry` pins for field `path`.
fn vectors_of<B: Backend + ?Sized>(
    backend: &mut B,
    entry: &SearchIndexEntry,
    def: &VectorDefinition,
    (path, asked): (&str, Vec<Asked>),
) -> Result<Vec<Vec<f32>>, CommandError> {
    let field = || -> Result<AutoEmbedField, CommandError> {
        def.fields
            .iter()
            .find_map(|f| match f {
                VectorField::AutoEmbed(a) if a.source == path => Some(a.clone()),
                _ => None,
            })
            .ok_or_else(|| {
                CommandError::new(UNKNOWN_ERROR, format!("{path} is not indexed as autoEmbed"))
            })
    };
    let mut out = Vec::with_capacity(asked.len());
    for a in asked {
        out.push(match a {
            Asked::Vector(v) => v,
            Asked::Text(text) => {
                let text = QueryText { text, model: None };
                embed_text(backend, &entry.models, &field()?, &text)?.vector
            }
        });
    }
    Ok(out)
}

/// `searchIndexRecall`: `{recall, perQuery}`, `recall` `null` without a query to measure.
pub fn recall<B: Backend + ?Sized>(ctx: &mut Ctx<'_, B>) -> Result<Document, CommandError> {
    let t = target(ctx)?;
    only(ctx.cmd, SEARCH_INDEX_RECALL, &[INDEX, QUERIES, SAMPLE, LIMIT, NUM_CANDIDATES, PATH])?;
    let index = args::string(ctx.cmd, SEARCH_INDEX_RECALL, INDEX)?
        .ok_or_else(|| args::missing(SEARCH_INDEX_RECALL, INDEX))?
        .to_owned();
    let asked = asked(ctx.cmd)?;
    let (limit, num_candidates) = sizes(ctx.cmd)?;
    let entry = ctx.backend.search_indexes(t.coll.id)?.into_iter().find(|e| e.name == index);
    let entry = entry.ok_or_else(|| not_found(&Pick::Name(index.clone()), &t.ns))?;
    if entry.kind != SearchIndexKind::VectorSearch {
        return Err(bad(format!(
            "{SEARCH_INDEX_RECALL} needs a vectorSearch index: {index} is a search index"
        )));
    }
    let (raw, _) = split_definition(&entry.definition)?;
    let def = VectorDefinition::read(&raw)
        .map_err(|e| CommandError::new(UNKNOWN_ERROR, e.message("")))?;
    let texts = matches!(&asked, Ok(list) if list.iter().any(|a| matches!(a, Asked::Text(_))));
    let path = path_of(ctx.cmd, &def, texts)?;
    let given = match asked {
        Ok(list) => Ok(vectors_of(ctx.backend, &entry, &def, (&path, list))?),
        Err(n) => Err(n),
    };
    let ask = RecallAsk { path, limit, num_candidates };
    // Both searches run inside one visit, over the segments brought to the command's mark.
    let measured =
        with_index(ctx.backend, ctx.shared, &t.ns, &t.coll, &entry, &[], |ix, _| match ix {
            Segments::Vector(ix) => match &given {
                Ok(queries) => ix.recall(&ask, queries),
                Err(n) => ix.recall(&ask, &ix.sample_vectors(&ask.path, *n)),
            },
            Segments::Search(_) => {
                Err(SearchError(format!("{} is not indexed as vector", ask.path)))
            }
        })?;
    ctx.backend.interrupted()?;
    let measured = measured.map_err(query_error)?;
    let per_query = measured.per_query.into_iter().map(Value::Double).collect();
    let recall = measured.mean.map_or(Value::Null, Value::Double);
    Ok(Document::new()
        .with("recall", recall)
        .with("perQuery", Value::Array(per_query))
        .with("ok", 1.0))
}
