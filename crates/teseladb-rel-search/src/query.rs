//! The type `tesela_query`: an operator of the search of 011 as JSON, where the path can be left out.

use teseladb_bson::{Document, RawDoc, Value, extjson};
use teseladb_rel_core::services::ScanKey;
use teseladb_rel_core::{Datum, FnCall, Session, SqlError, SqlResult, states};
use teseladb_search::index::MemIndex;
use teseladb_search::query::search::OPERATORS;

use crate::entry::Kind;
use crate::wrong;

/// The strategy of `@@@` with a text on its right.
pub const TEXT: u16 = 1;
/// The strategy of `@@@` with a `tesela_query` on its right.
pub const QUERY: u16 = 2;

/// The parts of a `compound`.
pub const PARTS: [&str; 4] = ["must", "should", "mustNot", "filter"];
/// The operators that say where they look with `path`.
const WITH_PATH: [&str; 10] = [
    "autocomplete",
    "equals",
    "exists",
    "in",
    "near",
    "phrase",
    "range",
    "regex",
    "text",
    "wildcard",
];
/// Those of them that look in several paths.
const ANY_PATH: [&str; 4] = ["phrase", "regex", "text", "wildcard"];
const QUERY_STRING: &str = "queryString";
const DEFAULT_PATH: &str = "defaultPath";

/// An operator with its options.
pub fn operator(name: &str, options: Document) -> Document {
    Document::new().with(name, options)
}

/// The query of a text.
pub fn query_string(text: &str) -> Document {
    operator(QUERY_STRING, Document::new().with("query", text))
}

fn malformed(text: &str) -> SqlError {
    let message = format!("invalid input syntax for type tesela_query: \"{text}\"");
    SqlError::new(states::INVALID_TEXT_REPRESENTATION, message)
}

/// The operator a text has.
pub fn read(text: &str) -> SqlResult<Document> {
    let query = extjson::parse(text).map_err(|_| malformed(text))?;
    if query.len() == 1 && query.iter().all(|(name, _)| OPERATORS.contains(&name)) {
        return Ok(query);
    }
    Err(malformed(text).detail("A query is a JSON object with one search operator."))
}

/// The JSON of a document.
pub fn json_text(document: &Document) -> SqlResult<String> {
    let bytes = document.to_bytes().map_err(|_| {
        SqlError::new(states::PROGRAM_LIMIT_EXCEEDED, "the search query is too large")
    })?;
    let raw = RawDoc::from_bytes(&bytes)
        .map_err(|_| SqlError::internal("a document of a search query"))?;
    Ok(extjson::to_relaxed(raw))
}

/// A query as a value.
pub fn to_datum(query: &Document) -> SqlResult<Datum> {
    Ok(Datum::text(json_text(query)?))
}

pub fn input(_: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    to_datum(&read(c.arg_str(0)?)?).map(Some)
}

pub fn output(_: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    Ok(Some(c.arg(0)?.clone()))
}

/// The query of a condition, before its paths are known.
pub fn of_key(key: &ScanKey) -> SqlResult<Document> {
    let argument =
        key.argument.as_ref().ok_or_else(|| SqlError::internal("a search for a null"))?;
    match key.strategy {
        TEXT => Ok(query_string(argument.as_str()?)),
        QUERY => read(argument.as_str()?),
        other => Err(SqlError::internal(format!("unrecognized strategy number: {other}"))),
    }
}

/// The parts of a `compound`, each a query or some of them.
fn each_part(options: &Document, mut f: impl FnMut(&str, &Document)) {
    for (part, value) in options.iter().filter(|(part, _)| PARTS.contains(part)) {
        match value {
            Value::Document(one) => f(part, one),
            Value::Array(some) => {
                some.iter().filter_map(Value::as_document).for_each(|q| f(part, q))
            }
            _ => {}
        }
    }
}

/// Whether a query says the name of a field, so that it can look in other columns.
pub fn names_fields(query: &Document) -> bool {
    query.iter().any(|(name, options)| {
        let Value::Document(options) = options else { return false };
        if name == "compound" {
            let mut found = false;
            each_part(options, |_, part| found |= names_fields(part));
            return found;
        }
        match (name, options.get("query")) {
            (QUERY_STRING, Some(Value::String(text))) => text.contains(':'),
            _ => options.get("path").is_some() || !WITH_PATH.contains(&name),
        }
    })
}

/// The column a query looks in when it does not say a field.
#[derive(Clone, Copy, Debug)]
pub struct Place<'a> {
    /// The index.
    pub index: &'a MemIndex,
    /// The name of the column.
    pub column: &'a str,
    /// What the column has.
    pub kind: Kind,
}

impl Place<'_> {
    fn below(&self) -> String {
        format!("{}.*", self.column)
    }

    /// A query with the paths it leaves out.
    pub fn complete(self, query: &Document) -> Document {
        let mut out = Document::new();
        for (name, options) in query.iter() {
            match options {
                Value::Document(options) if name == QUERY_STRING => {
                    return self.of_text(options);
                }
                Value::Document(options) if name == "compound" => {
                    out.push(name, self.of_parts(options));
                }
                Value::Document(options)
                    if WITH_PATH.contains(&name) && options.get("path").is_none() =>
                {
                    let path: Value = if self.kind == Kind::Json && ANY_PATH.contains(&name) {
                        Document::new().with("wildcard", self.below()).into()
                    } else {
                        self.column.into()
                    };
                    out.push(name, options.clone().with("path", path));
                }
                other => out.push(name, other.clone()),
            }
        }
        out
    }

    fn of_parts(self, options: &Document) -> Document {
        let mut out = Document::new();
        for (name, value) in options.iter() {
            let whole = |v: &Value| match v {
                Value::Document(query) => Value::Document(self.complete(query)),
                other => other.clone(),
            };
            let value = match value {
                Value::Array(some) if PARTS.contains(&name) => {
                    Value::Array(some.iter().map(whole).collect())
                }
                one if PARTS.contains(&name) => whole(one),
                other => other.clone(),
            };
            out.push(name, value);
        }
        out
    }

    /// In a document, a text is looked for in each of its texts.
    fn of_text(self, options: &Document) -> Document {
        if options.get(DEFAULT_PATH).is_some() {
            return operator(QUERY_STRING, options.clone());
        }
        let on = |path: &str| operator(QUERY_STRING, options.clone().with(DEFAULT_PATH, path));
        if self.kind != Kind::Json {
            return on(self.column);
        }
        let paths = self.index.paths(&self.below());
        match &paths[..] {
            [] => on(self.column),
            [path] => on(path),
            _ => {
                let each = paths.iter().map(|path| Value::Document(on(path))).collect();
                operator("compound", Document::new().with("should", Value::Array(each)))
            }
        }
    }
}

/// One query with all of these, whose scores are added, over the rows that meet the filters. `None` without any.
pub fn all_of(mut queries: Vec<Document>, filters: Vec<Document>) -> Option<Document> {
    if queries.len() == 1 && filters.is_empty() {
        return queries.pop();
    }
    let mut parts = Document::new();
    for (part, of) in [("must", queries), ("filter", filters)] {
        if !of.is_empty() {
            parts.push(part, Value::Array(of.into_iter().map(Value::Document).collect()));
        }
    }
    (!parts.is_empty()).then(|| operator("compound", parts))
}

/// The error of a query the index cannot run.
pub fn failed(e: teseladb_search::query::search::SearchError) -> SqlError {
    wrong("the search query is wrong").detail(e.0)
}
