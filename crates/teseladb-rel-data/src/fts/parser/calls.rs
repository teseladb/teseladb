//! The functions that show what a parser does. Translated from tsearch/wparser.c of the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_core::functions::{F_PG_TS_PARSER_IS_VISIBLE, F_REGNAMESPACEIN};
use teseladb_rel_core::ids::pg_collation::DEFAULT_COLLATION_OID;
use teseladb_rel_core::ids::pg_type::{INT4OID, TEXTOID};
use teseladb_rel_core::ids::{pg_database, pg_ts_parser};
use teseladb_rel_core::row::{Attribute, TupleDesc};
use teseladb_rel_core::{
    CacheId, Datum, FnCall, FnTable, Oid, Row, Session, SqlError, SqlResult, states,
};

use super::Kinds;
use crate::composite::row::anonymous;
use crate::fts::config::{parser, tokens};
use crate::fts::dict::with_context;
use crate::support::{is_space, next_of};

/// The longest name, in bytes.
const MAX_NAME: usize = 63;

/// The parts of a name with dots, or `None` if it is not one.
fn parts(text: &str) -> Option<Vec<String>> {
    let trim = |text: &str| -> usize { text.bytes().take_while(|b| is_space(*b)).count() };
    let mut rest = &text[trim(text)..];
    let mut parts = Vec::new();
    loop {
        let mut name = String::new();
        if rest.starts_with('"') {
            let mut again = false;
            while let Some(quoted) = rest.strip_prefix('"') {
                // Two quotes are one of the name.
                if again {
                    name.push('"');
                }
                again = true;
                let end = quoted.find('"')?;
                name.push_str(&quoted[..end]);
                rest = &quoted[end + 1..];
            }
        } else {
            let end = rest.find(|c: char| c == '.' || c.is_ascii() && is_space(c as u8));
            let (word, more) = rest.split_at(end.unwrap_or(rest.len()));
            name = word.to_ascii_lowercase();
            rest = more;
        }
        if name.is_empty() {
            return None;
        }
        name.truncate(name.floor_char_boundary(MAX_NAME));
        parts.push(name);
        rest = &rest[trim(rest)..];
        if rest.is_empty() {
            return Some(parts);
        }
        rest = rest.strip_prefix('.')?;
        rest = &rest[trim(rest)..];
    }
}

/// Whether a name with three parts is of this database. It fails if it is of another one.
fn is_here(s: &mut Session, names: &[String]) -> SqlResult<bool> {
    let [database, _, _] = names else { return Ok(false) };
    let here = s.lookup(CacheId::Databaseoid, &[s.database.into()])?;
    if let Some(here) = here
        && here.str(pg_database::DATNAME)? == database
    {
        return Ok(true);
    }
    let message = format!("cross-database references are not implemented: {}", names.join("."));
    Err(SqlError::new(states::FEATURE_NOT_SUPPORTED, message))
}

/// The parser with a name.
fn named(s: &mut Session, text: &str) -> SqlResult<Oid> {
    let invalid = || SqlError::new(states::INVALID_NAME, "invalid name syntax");
    let names = parts(text).ok_or_else(invalid)?;
    let row = match &names[..] {
        [name] => {
            let catalog = s.catalog();
            let key = [(pg_ts_parser::PRSNAME, name.as_str().into())];
            let mut visible = None;
            for row in catalog.scan(s, pg_ts_parser::TSPARSER_RELATION_ID, &key)? {
                let oid = row.oid(pg_ts_parser::OID)?;
                let seen = s.call(F_PG_TS_PARSER_IS_VISIBLE, Oid::INVALID, &[Some(oid.into())])?;
                if seen.map_or(Ok(false), |v| v.as_bool())? {
                    visible = Some(row);
                }
            }
            visible
        }
        [.., schema, name] if names.len() == 2 || is_here(s, &names)? => {
            let quoted = format!("\"{}\"", schema.replace('"', "\"\""));
            let schema = s.call(F_REGNAMESPACEIN, Oid::INVALID, &[Some(quoted.into())])?;
            let schema = schema.unwrap_or_else(|| Oid::INVALID.into());
            s.lookup(CacheId::Tsparsernamensp, &[name.as_str().into(), schema])?
        }
        _ => {
            let message =
                format!("improper qualified name (too many dotted names): {}", names.join("."));
            return Err(SqlError::new(states::SYNTAX_ERROR, message));
        }
    };
    let missing = || {
        let message = format!("text search parser \"{}\" does not exist", names.join("."));
        SqlError::new(states::UNDEFINED_OBJECT, message)
    };
    row.ok_or_else(missing)?.oid(pg_ts_parser::OID)
}

fn parser_of(s: &mut Session, call: &FnCall<'_>, by_name: bool) -> SqlResult<Oid> {
    if by_name { named(s, call.arg_str(0)?) } else { call.arg_oid(0) }
}

fn columns(names: &[&str]) -> TupleDesc {
    let number = |name: &str| Attribute::new(name, INT4OID, -1, Oid::INVALID);
    let text = |name: &&str| Attribute::new(*name, TEXTOID, -1, DEFAULT_COLLATION_OID);
    TupleDesc::new([number("tokid")].into_iter().chain(names.iter().map(text)).collect())
}

fn token_type(s: &mut Session, call: &mut FnCall<'_>, by_name: bool) -> SqlResult<Option<Datum>> {
    next_of(call, |call| {
        let oid = parser_of(s, call, by_name)?;
        let function = parser(s, oid)?.oid(pg_ts_parser::PRSLEXTYPE)?;
        if !function.is_valid() {
            let message = format!("method lextype isn't defined for text search parser {oid}");
            return Err(SqlError::internal(message));
        }
        let given = with_context(s, function, Rc::new(()))?;
        let kinds = given.and_then(|kinds| kinds.downcast::<Kinds>().ok()).unwrap_or_default();
        let desc = columns(&["alias", "description"]);
        let mut rows = Vec::with_capacity(kinds.len());
        for (n, name, what) in *kinds {
            let row = Row(vec![Some(n.into()), Some(name.into()), Some(what.into())]);
            rows.push(anonymous(s, &desc, row).map(Some));
        }
        Ok(rows.into_iter())
    })
}

fn parse(s: &mut Session, call: &mut FnCall<'_>, by_name: bool) -> SqlResult<Option<Datum>> {
    next_of(call, |call| {
        let oid = parser_of(s, call, by_name)?;
        let text: Rc<str> = Rc::from(call.arg_str(1)?);
        let mut tokens = tokens(s, oid, &text)?;
        let desc = columns(&["token"]);
        let mut rows = Vec::new();
        while let Some(token) = tokens.next(s)? {
            let row = Row(vec![Some(token.kind.into()), Some(text[token.at].into())]);
            rows.push(anonymous(s, &desc, row).map(Some));
        }
        Ok(rows.into_iter())
    })
}

/// The functions of this module.
pub fn register(table: &mut FnTable) {
    table.add(&[
        ("ts_token_type_byid", |s, c| token_type(s, c, false)),
        ("ts_token_type_byname", |s, c| token_type(s, c, true)),
        ("ts_parse_byid", |s, c| parse(s, c, false)),
        ("ts_parse_byname", |s, c| parse(s, c, true)),
    ]);
}
