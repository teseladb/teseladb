//! The functions that write a `tesela_query`.

use teseladb_bson::{Document, Value};
use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::pg_type::TEXTOID;
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::{Datum, FnCall, Session, SqlError, SqlResult};
use teseladb_rel_data::json::jsonb::Container;

use crate::entry::{ValueType, json};
use crate::query::{PARTS, operator, query_string, read, to_datum};
use crate::wrong;

type Answer = SqlResult<Option<Datum>>;

fn given(name: &str, options: Document) -> Answer {
    to_datum(&operator(name, options)).map(Some)
}

/// An argument that must be there. These functions take nulls, because the field can be one.
fn needed<'a>(c: &'a FnCall<'_>, n: usize, name: &str) -> SqlResult<&'a Datum> {
    c.arg_opt(n).ok_or_else(|| wrong(format!("the argument \"{name}\" cannot be null")))
}

fn text<'a>(c: &'a FnCall<'_>, n: usize, name: &str) -> SqlResult<&'a str> {
    needed(c, n, name)?.as_str()
}

fn number(c: &FnCall<'_>, n: usize, name: &str) -> SqlResult<i32> {
    needed(c, n, name)?.as_i32()
}

/// Adds the field, if there is one.
fn on(options: Document, c: &FnCall<'_>, n: usize, option: &str) -> SqlResult<Document> {
    Ok(match c.arg_opt(n) {
        Some(field) => options.with(option, field.as_str()?),
        None => options,
    })
}

/// `tesela_parse(query, field)`
pub fn parse(_: &mut Session, c: &mut FnCall<'_>) -> Answer {
    let query = query_string(text(c, 0, "query")?);
    let options = query.get("queryString").and_then(Value::as_document).cloned();
    given("queryString", on(options.unwrap_or_default(), c, 1, "defaultPath")?)
}

/// `tesela_match(query, all_terms, field)`
pub fn any_or_all(_: &mut Session, c: &mut FnCall<'_>) -> Answer {
    let mut options = Document::new().with("query", text(c, 0, "query")?);
    if needed(c, 1, "all_terms")?.as_bool()? {
        options.push("matchCriteria", "all");
    }
    given("text", on(options, c, 2, "path")?)
}

/// `tesela_phrase(query, slop, field)`
pub fn phrase(_: &mut Session, c: &mut FnCall<'_>) -> Answer {
    let options = Document::new().with("query", text(c, 0, "query")?);
    given("phrase", on(options.with("slop", number(c, 1, "slop")?), c, 2, "path")?)
}

/// `tesela_prefix(prefix, field)`
pub fn prefix(_: &mut Session, c: &mut FnCall<'_>) -> Answer {
    let prefix = text(c, 0, "prefix")?;
    let mut pattern = String::with_capacity(prefix.len() + 1);
    // What the index has of a text is in lower case.
    for letter in prefix.to_lowercase().chars() {
        if matches!(letter, '*' | '?' | '\\') {
            pattern.push('\\');
        }
        pattern.push(letter);
    }
    pattern.push('*');
    let options = Document::new().with("query", pattern).with("allowAnalyzedField", true);
    given("wildcard", on(options, c, 1, "path")?)
}

/// `tesela_fuzzy(query, edits, prefix_length, field)`
pub fn fuzzy(_: &mut Session, c: &mut FnCall<'_>) -> Answer {
    let how = Document::new()
        .with("maxEdits", number(c, 1, "edits")?)
        .with("prefixLength", number(c, 2, "prefix_length")?);
    let options = Document::new().with("query", text(c, 0, "query")?).with("fuzzy", how);
    given("text", on(options, c, 3, "path")?)
}

/// `tesela_more_like(document)`
pub fn more_like(_: &mut Session, c: &mut FnCall<'_>) -> Answer {
    match json(Container::new(c.arg(0)?)?.as_item())? {
        Value::Document(like) => given("moreLikeThis", Document::new().with("like", like)),
        _ => Err(wrong("the document to look for others like it is not an object")),
    }
}

/// A value of any of the types an index can have.
fn value(s: &mut Session, c: &FnCall<'_>, n: usize) -> SqlResult<Option<Value>> {
    let Some(value) = c.arg_opt(n).cloned() else { return Ok(None) };
    let type_oid = c.info.arg_types.get(n).copied().unwrap_or(TEXTOID);
    ValueType::of(s, type_oid)?.value(s, &value).map(Some)
}

/// `tesela_term(value, field)`
pub fn term(s: &mut Session, c: &mut FnCall<'_>) -> Answer {
    let value = value(s, c, 0)?.ok_or_else(|| wrong("the argument \"value\" cannot be null"))?;
    given("equals", on(Document::new().with("value", value), c, 1, "path")?)
}

/// `tesela_range(lower, upper, bounds, field)`
pub fn range(s: &mut Session, c: &mut FnCall<'_>) -> Answer {
    let (low, high) = match text(c, 2, "bounds")? {
        "[]" => ("gte", "lte"),
        "[)" => ("gte", "lt"),
        "(]" => ("gt", "lte"),
        "()" => ("gt", "lt"),
        _ => {
            let hint = "Valid values are \"[]\", \"[)\", \"(]\", and \"()\".";
            return Err(wrong("invalid range bound flags").hint(hint));
        }
    };
    let mut options = Document::new();
    for (n, name) in [low, high].into_iter().enumerate() {
        if let Some(value) = value(s, c, n)? {
            options.push(name, value);
        }
    }
    if options.is_empty() {
        return Err(wrong("a search range needs at least one of its ends"));
    }
    given("range", on(options, c, 3, "path")?)
}

/// `tesela_exists(field)`
pub fn exists(_: &mut Session, c: &mut FnCall<'_>) -> Answer {
    given("exists", on(Document::new(), c, 0, "path")?)
}

/// `tesela_boolean(must, should, must_not, filter)`
pub fn boolean(_: &mut Session, c: &mut FnCall<'_>) -> Answer {
    let layout =
        ElementLayout::builtin(TEXTOID).ok_or_else(|| SqlError::internal("text has no layout"))?;
    let mut options = Document::new();
    for (n, part) in PARTS.into_iter().enumerate() {
        let Some(queries) = c.arg_opt(n) else { continue };
        let queries = Array::from_datum(queries, layout)?.values;
        if queries.is_empty() {
            continue;
        }
        let read = |q: &Datum| read(q.as_str()?).map(Value::Document);
        let queries = queries.iter().flatten().map(read).collect::<SqlResult<Vec<_>>>()?;
        options.push(part, Value::Array(queries));
    }
    if options.is_empty() {
        return Err(wrong("a boolean search query needs at least one query"));
    }
    given("compound", options)
}

/// `tesela_semantic(query, nearest, field)`
pub fn semantic(_: &mut Session, c: &mut FnCall<'_>) -> Answer {
    let nearest = number(c, 1, "nearest")?;
    if nearest < 1 {
        return Err(wrong("a search by meaning gives at least one row"));
    }
    let options = Document::new().with("query", text(c, 0, "query")?).with("limit", nearest);
    given("vectorSearch", on(options, c, 2, "path")?)
}

/// `tesela_boost(query, factor)`
pub fn boost(_: &mut Session, c: &mut FnCall<'_>) -> Answer {
    let factor = c.arg(1)?.as_f32()?;
    if !(factor > 0.0 && factor.is_finite()) {
        return Err(wrong("the factor of a search query must be a number above 0"));
    }
    let query = read(c.arg_str(0)?)?;
    let score = Document::new().with("boost", Document::new().with("value", f64::from(factor)));
    let mut out = Document::new();
    for (name, options) in query.iter() {
        let mut options = options.as_document().cloned().unwrap_or_default();
        options.insert("score", score.clone());
        out.push(name, options);
    }
    to_datum(&out).map(Some)
}
