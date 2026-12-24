//! The functions that look for the nodes of a value with a path.

use std::collections::BTreeMap;

use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::row::Row;
use teseladb_rel_core::{Datum, FnCall, FnTable, Oid, Session, SqlError, SqlResult, states};

use super::decl;
use super::parser::{Options, Parser};
use super::report::Reports;
use super::tree::{Document, ROOT};
use super::value::{error_of, of_item, warn, written};
use super::values::{escape, text_of};
use super::xpath::{Expr, Item, Paths, Value, compile, number_text};
use crate::array::{put_together, take_apart};

pub(super) fn register(table: &mut FnTable) {
    table.add(&[
        ("xpath", |s, call| {
            let mut values = Vec::new();
            search(s, call, &mut |s, paths, value| {
                values = to_values(s, paths, value)?;
                Ok(())
            })?;
            put_together(s, &Array::vector(t::XMLOID, values)).map(Some)
        }),
        ("xmlexists", exists),
        ("xpath_exists", exists),
        ("xmltable", rows),
    ]);
}

const WRONG_PATH: &str = "invalid XPath expression";
const WRONG_RESULT: &str = "could not create XPath object";

/// A document as the paths read it: with its entities as they are.
fn open(s: &Session, text: &str) -> SqlResult<Document> {
    let options = Options { replaces: false, defaults: false, keeps_blanks: true };
    let mut reports = Reports::new(true);
    // Only here can a document start with the mark of its encoding.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let document = Parser::new(text, options, &mut reports).document();
    warn(s, &mut reports);
    if reports.failed {
        let message = "could not parse XML document";
        return Err(error_of(states::INVALID_XML_DOCUMENT, message, &reports.errors));
    }
    Ok(document)
}

fn path_of(text: &str) -> SqlResult<Expr> {
    let wrong = |detail| error_of(states::INVALID_ARGUMENT_FOR_XQUERY, WRONG_PATH, detail);
    compile(text).map_err(wrong)
}

fn evaluate(paths: &Paths<'_>, expr: &Expr, item: Item) -> SqlResult<Value> {
    paths.evaluate(expr, item).map_err(|detail| {
        let wrong = || error_of(states::INVALID_ARGUMENT_FOR_XQUERY, WRONG_RESULT, detail);
        paths.stopped.take().unwrap_or_else(wrong)
    })
}

/// The prefixes of an array of pairs, whose nulls matter when each one is used.
fn prefixes(s: &mut Session, value: Option<&Datum>) -> SqlResult<Vec<Option<Datum>>> {
    let Some(value) = value else { return Ok(Vec::new()) };
    let array = take_apart(s, value)?.0;
    match array.lengths[..] {
        [] | [_, 2] => Ok(array.values),
        _ => {
            let message = "invalid array for XML namespace mapping";
            Err(SqlError::new(states::DATA_EXCEPTION, message).detail(
                "The array must be two-dimensional with length of the second axis equal to 2.",
            ))
        }
    }
}

type Found<'a> = &'a mut dyn FnMut(&mut Session, &Paths<'_>, Value) -> SqlResult<()>;

/// Evaluates the path of the first argument in the document of the second, with the prefixes of the third.
fn search(s: &mut Session, call: &FnCall<'_>, found: Found<'_>) -> SqlResult<()> {
    let pairs = prefixes(s, call.arg_opt(2))?;
    let path = call.arg_str(0)?;
    let text = call.arg_str(1)?;
    if path.is_empty() {
        let message = "empty XPath expression";
        return Err(SqlError::new(states::INVALID_ARGUMENT_FOR_XQUERY, message));
    }
    // The declaration can say an encoding, and the text is always in the one of the database.
    let start = decl::parse(text).map_or(0, |found| found.length);
    let document = open(s, &text[start..])?;
    let mut paths = Paths::new(&document, s);
    for pair in pairs.chunks(2) {
        let [Some(name), Some(uri)] = pair else {
            let message = "neither namespace name nor URI may be null";
            return Err(SqlError::new(states::NULL_VALUE_NOT_ALLOWED, message));
        };
        let (name, uri) = (name.as_str()?, uri.as_str()?);
        if name.is_empty() {
            return Err(SqlError::internal(format!(
                "could not register XML namespace with name \"{name}\" and URI \"{uri}\""
            )));
        }
        paths.prefixes.insert(name.to_owned(), uri.to_owned());
    }
    let expr = path_of(path)?;
    let value = evaluate(&paths, &expr, Item::new(ROOT))?;
    let Paths { prefixes, .. } = paths;
    found(
        s,
        &Paths { document: &document, prefixes, env: None, stopped: Default::default() },
        value,
    )
}

fn exists(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let mut is_there = false;
    search(s, call, &mut |_, _, value| {
        // A value that is not a set of nodes is always there.
        is_there = !matches!(value, Value::Nodes(nodes) if nodes.is_empty());
        Ok(())
    })?;
    Ok(Some(is_there.into()))
}

/// The nodes a path found, or the only value it gave.
fn to_values(s: &mut Session, paths: &Paths<'_>, value: Value) -> SqlResult<Vec<Option<Datum>>> {
    let text = match value {
        Value::Nodes(nodes) => {
            let texts = nodes.iter().map(|item| of_item(paths.document, *item));
            return Ok(texts.map(|text| Some(text.into_bytes().into())).collect());
        }
        Value::Bool(value) => value.to_string(),
        Value::Number(value) => text_of(s, &value.into(), t::FLOAT8OID, true)?,
        Value::Text(text) => escape(&text),
    };
    Ok(vec![Some(text.into_bytes().into())])
}

/// A column of `XMLTABLE`.
struct Column {
    /// Without one it is the number of the row, which is not made here.
    path: Option<Expr>,
    is_xml: bool,
    is_numeric: bool,
}

/// The rows of `XMLTABLE`. The executor gives the document, the path of the rows, how many namespaces there are, the name
/// and the address of each one, and the path and the type of each column.
fn rows(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    /// What there is before the namespaces.
    const FIRST: usize = 3;
    const NUMERIC: u8 = b'N';
    let empty = |what: &str| {
        let message = format!("{what} path filter must not be empty string");
        SqlError::new(states::INVALID_ARGUMENT_FOR_XQUERY, message)
    };
    let text = written(s, call.arg_str(0)?, None)?;
    let document = open(s, &text)?;
    let count = usize::try_from(call.arg_i32(2)?).unwrap_or(0) * 2;
    let rest = call.args.get(FIRST..).unwrap_or_default();
    let (spaces, columns) = rest.split_at_checked(count).unwrap_or_default();
    let mut prefixes = BTreeMap::new();
    for pair in spaces.as_chunks::<2>().0 {
        let (Some(name), Some(uri)) = (&pair[0], &pair[1]) else {
            return Err(SqlError::new(
                states::FEATURE_NOT_SUPPORTED,
                "DEFAULT namespace is not supported",
            ));
        };
        let name = name.as_str()?;
        if name.is_empty() {
            let message = "could not set XML namespace";
            return Err(SqlError::new(states::INVALID_ARGUMENT_FOR_XQUERY, message));
        }
        prefixes.insert(name.to_owned(), uri.as_str()?.to_owned());
    }
    let row_path = call.arg_str(1)?;
    if row_path.is_empty() {
        return Err(empty("row"));
    }
    let row_path = path_of(row_path)?;
    let mut wanted = Vec::with_capacity(columns.len() / 2);
    for column in columns.as_chunks::<2>().0 {
        let path = match &column[0] {
            None => None,
            Some(path) if path.as_str()?.is_empty() => return Err(empty("column")),
            Some(path) => Some(path_of(path.as_str()?)?),
        };
        let type_oid = column[1].as_ref().map_or(Ok(Oid::INVALID), Datum::as_oid)?;
        let is_numeric =
            path.is_some() && s.type_info(type_oid)?.row.char(t::TYPCATEGORY)? == NUMERIC;
        wanted.push(Column { path, is_xml: type_oid == t::XMLOID, is_numeric });
    }
    let paths = Paths { prefixes, ..Paths::new(&document, s) };
    let mut out = Vec::new();
    if let Value::Nodes(nodes) = evaluate(&paths, &row_path, Item::new(ROOT))? {
        for item in nodes {
            let row = wanted.iter().map(|column| of_column(&paths, column, item));
            out.push(Row(row.collect::<SqlResult<_>>()?));
        }
    }
    call.state.set.rows = Some(out);
    Ok(None)
}

/// The text of a column of a row.
fn of_column(paths: &Paths<'_>, column: &Column, item: Item) -> SqlResult<Option<Datum>> {
    let Some(path) = &column.path else { return Ok(None) };
    let text = match evaluate(paths, path, item)? {
        Value::Nodes(nodes) if nodes.is_empty() => return Ok(None),
        Value::Nodes(nodes) if column.is_xml => {
            nodes.iter().map(|item| of_item(paths.document, *item)).collect()
        }
        Value::Nodes(nodes) if nodes.len() > 1 => {
            let message = "more than one value returned by column XPath expression";
            return Err(SqlError::new(states::CARDINALITY_VIOLATION, message));
        }
        value @ (Value::Nodes(_) | Value::Text(_)) => {
            let is_text = matches!(value, Value::Text(_));
            let text = paths.text(&value);
            if is_text && column.is_xml { escape(&text) } else { text }
        }
        Value::Bool(value) if column.is_numeric => i32::from(value).to_string(),
        Value::Bool(value) => value.to_string(),
        Value::Number(value) => number_text(value),
    };
    Ok(Some(text.into_bytes().into()))
}
