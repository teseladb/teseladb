//! The functions over the rows a search found, which read what the session remembers of the searches of the transaction.

use std::rc::Rc;

use teseladb_bson::{Document, Value};
use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::pg_type::TEXTOID;
use teseladb_rel_core::index_method::{Search, SearchIndex, Searches};
use teseladb_rel_core::record::{Record, deform};
use teseladb_rel_core::{Datum, FnCall, Session, SqlError, SqlResult, states};
use teseladb_rel_data::json::jsonb::{self, Container};
use teseladb_rel_data::support::agg::{set_state, state};
use teseladb_search::query::search;

use crate::entry::json;
use crate::index::TextIndex;
use crate::query::{failed, json_text, names_fields, of_key};
use crate::wrong;

const HINT: &str = "Create an index with \"USING tesela_search\" on the columns of the search.";

fn no_index(what: &str) -> SqlError {
    SqlError::new(states::FEATURE_NOT_SUPPORTED, format!("{what} needs a search index")).hint(HINT)
}

/// `@@@` out of an index. The rows an index gives are not looked at again, except one that another transaction changed
/// after: the index of the same search says if it still meets it.
pub fn matches(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let (value, query) = (c.arg(0)?.clone(), c.arg(1)?.clone());
    let found = s.slot::<Searches>().all().into_iter().find_map(|search| {
        let same = |k: &&_| {
            let k: &teseladb_rel_core::services::ScanKey = k;
            k.argument.as_ref() == Some(&query) && k.function == c.info.oid
        };
        let key = search.keys.iter().find(same)?.clone();
        Some((search, key))
    });
    let Some((search, key)) = found else { return Err(no_index("operator @@@")) };
    if names_fields(&of_key(&key)?) {
        // The other columns of the row are not here.
        let message = "could not check a search again after a concurrent change";
        return Err(SqlError::new(states::T_R_SERIALIZATION_FAILURE, message));
    }
    let mut values = vec![None; key.column.max(1) as usize];
    values[key.column.max(1) as usize - 1] = Some(value);
    let entry = search.index.entry(s, &values)?;
    let keys = search.index.prepare(s, &[key])?;
    let mut rows = search.index.rows();
    rows.put(&[], entry.as_deref())?;
    Ok(Some((!rows.find(&keys, None)?.is_empty()).into()))
}

/// The searches of the table of a row, and the row.
fn searches(s: &mut Session, row: &Datum) -> SqlResult<(Vec<Search>, teseladb_rel_core::Row)> {
    let (_, type_oid, _) = Record::header(row)?;
    let relation = s.type_info(type_oid)?.relation;
    let searches = s.slot::<Searches>().of(relation);
    let (_, row) = deform(s, row)?;
    Ok((searches, row))
}

/// The last search that found a row, what its index keeps of the row and its score.
fn found(s: &mut Session, row: &Datum) -> SqlResult<Option<(Search, Vec<u8>, f32)>> {
    let (searches, row) = searches(s, row)?;
    for search in searches {
        let Some(entry) = (search.entry_of.clone())(s, &row)? else { continue };
        if let Some(score) = search.scores.get(&entry[..]).copied() {
            return Ok(Some((search, entry, score)));
        }
    }
    Ok(None)
}

/// `tesela_score(row)`
pub fn score(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let row = c.arg(0)?.clone();
    Ok(found(s, &row)?.map(|(_, _, score)| score.into()))
}

fn text_index(index: &dyn SearchIndex) -> SqlResult<&TextIndex> {
    let index = index.as_any().downcast_ref::<TextIndex>();
    index.ok_or_else(|| SqlError::internal("the search is of another access method"))
}

/// `tesela_highlight(row, field, start, stop, fragments)`
pub fn highlight(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let (start, stop) = (c.arg_str(2)?.to_owned(), c.arg_str(3)?.to_owned());
    let (field, fragments) = (c.arg_str(1)?.to_owned(), c.arg(4)?.as_i32()?);
    let row = c.arg(0)?.clone();
    let Some((search, entry, _)) = found(s, &row)? else { return Ok(None) };
    let own = text_index(&*search.index)?;
    let index = own.index([(&[][..], &entry[..])].into_iter())?;
    let how = Document::new().with("path", field).with("maxNumPassages", fragments);
    let Some(query) = own.query(s, &index, &search.keys)? else { return Ok(None) };
    let query = query.with("highlight", how);
    let marked = search::highlights(&index, &query, &[]).map_err(failed)?;
    let Some(Value::Array(marked)) = marked else { return Ok(None) };
    let texts = marked.iter().filter_map(Value::as_document).map(|one| {
        let mut out = String::new();
        let Some(Value::Array(pieces)) = one.get("texts") else { return Some(Datum::text(out)) };
        for piece in pieces.iter().filter_map(Value::as_document) {
            let Some(Value::String(text)) = piece.get("value") else { continue };
            if matches!(piece.get("type"), Some(Value::String(kind)) if kind == "hit") {
                out.extend([&start[..], text, &stop]);
            } else {
                out.push_str(text);
            }
        }
        Some(Datum::text(out))
    });
    let layout = s.type_info(TEXTOID)?.layout;
    Array::vector(TEXTOID, texts.collect()).to_datum(layout).map(Some)
}

/// What `tesela_facets` keeps between rows.
struct Facets {
    index: Rc<dyn SearchIndex>,
    asked: Document,
    entries: Vec<Vec<u8>>,
}

/// The step of `tesela_facets(row, facets)`.
pub fn facets_step(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let Some(row) = c.arg_opt(1).cloned() else { return Ok(None) };
    let (searches, row) = searches(s, &row)?;
    let Some(search) = searches.into_iter().next() else {
        return Err(no_index("function tesela_facets"));
    };
    let entry = (search.entry_of)(s, &row)?;
    if state::<Facets>(c)?.is_none() {
        let asked = c.arg_opt(2).ok_or_else(|| wrong("the facets cannot be null"))?;
        let Value::Document(asked) = json(Container::new(asked)?.as_item())? else {
            return Err(wrong("the facets are not a JSON object"));
        };
        set_state(c, Facets { index: search.index, asked, entries: Vec::new() })?;
    }
    if let Some(facets) = state::<Facets>(c)? {
        facets.entries.extend(entry);
    }
    Ok(None)
}

/// The end of `tesela_facets`: the buckets of each facet; null without rows.
pub fn facets_end(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let Some(facets) = state::<Facets>(c)? else { return Ok(None) };
    let keys: Vec<[u8; 8]> = (0..facets.entries.len() as u64).map(u64::to_be_bytes).collect();
    let entries = keys.iter().map(|k| &k[..]).zip(facets.entries.iter().map(|e| &e[..]));
    let index = text_index(&*facets.index)?.index(entries)?;
    let asked = Document::new().with("facet", Document::new().with("facets", facets.asked.clone()));
    let answer = search::meta(&index, &asked).map_err(failed)?;
    let answer = answer.get("facet").and_then(Value::as_document).cloned().unwrap_or_default();
    let text = json_text(&answer)?;
    let tree = jsonb::from_text(s, text.as_bytes(), false)?;
    tree.to_datum().map(Some)
}
