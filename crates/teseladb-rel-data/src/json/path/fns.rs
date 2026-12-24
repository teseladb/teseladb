//! The type `jsonpath` and the functions and the operators of `jsonb` that take a path.

use teseladb_rel_core::{Datum, FnCall, FnTable, Session, SqlError, SqlResult, states};

use super::exec::{Outcome, run};
use super::value::{Value, wrap};
use super::vars::Vars;
use super::{flat, parse, text};
use crate::support::wire::Message;
use crate::support::{Read, finish, next_of, soft};

/// The version of the binary format.
const BINARY_VERSION: u8 = 1;

pub(super) fn register(table: &mut FnTable) {
    table.add(&[
        ("jsonpath_in", |s, call| {
            let keep = call.state.soft_error.is_some();
            let path = read(s, call.arg_bytes(0)?, keep);
            finish(call, path.map(Some))
        }),
        ("jsonpath_recv", |s, call| {
            let mut message = Message::new(call.arg_bytes(0)?);
            let version = message.u8()?;
            if version != BINARY_VERSION {
                let what = format!("unsupported jsonpath version number: {version}");
                return Err(SqlError::internal(what));
            }
            Ok(Some(read(s, message.rest, false).map_err(SqlError::from)?))
        }),
        ("jsonpath_out", |s, call| Ok(Some(text::to_text(s, call.arg_bytes(0)?)?.into()))),
        ("jsonpath_send", |s, call| {
            let mut out = vec![BINARY_VERSION];
            out.extend(text::to_text(s, call.arg_bytes(0)?)?);
            Ok(Some(out.into()))
        }),
        ("jsonb_path_exists", |s, call| exists(s, call, false)),
        ("jsonb_path_exists_tz", |s, call| exists(s, call, true)),
        ("jsonb_path_exists_opr", |s, call| exists(s, call, false)),
        ("jsonb_path_match", |s, call| matches(s, call, false)),
        ("jsonb_path_match_tz", |s, call| matches(s, call, true)),
        ("jsonb_path_match_opr", |s, call| matches(s, call, false)),
        ("jsonb_path_query", |s, call| next_of(call, |call| query(s, call, false))),
        ("jsonb_path_query_tz", |s, call| next_of(call, |call| query(s, call, true))),
        ("jsonb_path_query_array", |s, call| {
            let found = all(s, call, false)?;
            wrap(s, &found).map(Some)
        }),
        ("jsonb_path_query_array_tz", |s, call| {
            let found = all(s, call, true)?;
            wrap(s, &found).map(Some)
        }),
        ("jsonb_path_query_first", |s, call| first(s, call, false)),
        ("jsonb_path_query_first_tz", |s, call| first(s, call, true)),
    ]);
}

/// The value of a path from its text.
fn read(s: &mut Session, text: &[u8], keep_errors: bool) -> Read<Datum> {
    match parse::parse(s, text, keep_errors)? {
        Some(path) => Ok(flat::write(s, &path)?.into()),
        None => {
            let text = String::from_utf8_lossy(text);
            soft(SqlError::new(
                states::INVALID_TEXT_REPRESENTATION,
                format!("invalid input syntax for type jsonpath: \"{text}\""),
            ))
        }
    }
}

/// The variables and whether the errors are left out. The operators have no variables and no errors.
fn options(call: &FnCall<'_>) -> SqlResult<(Vars, bool)> {
    match call.args.get(2..4) {
        Some(_) => Ok((Vars::Document(call.arg(2)?.clone()), call.arg_bool(3)?)),
        None => Ok((Vars::None, true)),
    }
}

fn exists(s: &mut Session, call: &FnCall<'_>, zoned: bool) -> SqlResult<Option<Datum>> {
    let (vars, silent) = options(call)?;
    let done = run(s, call.arg(1)?, &vars, call.arg(0)?, !silent, None, zoned)?;
    Ok((done != Outcome::Failed).then(|| (done == Outcome::Found).into()))
}

/// Every item a path gives, up to its error if it is left out.
fn all(s: &mut Session, call: &FnCall<'_>, zoned: bool) -> SqlResult<Vec<Value>> {
    let (vars, silent) = options(call)?;
    let mut found = Vec::new();
    run(s, call.arg(1)?, &vars, call.arg(0)?, !silent, Some(&mut found), zoned)?;
    Ok(found)
}

fn matches(s: &mut Session, call: &FnCall<'_>, zoned: bool) -> SqlResult<Option<Datum>> {
    let found = all(s, call, zoned)?;
    match &found[..] {
        [Value::Bool(v)] => Ok(Some((*v).into())),
        [Value::Null] => Ok(None),
        _ if options(call)?.1 => Ok(None),
        _ => Err(SqlError::new(
            states::SINGLETON_SQL_JSON_ITEM_REQUIRED,
            "single boolean result is expected",
        )),
    }
}

fn query(
    s: &mut Session,
    call: &FnCall<'_>,
    zoned: bool,
) -> SqlResult<impl Iterator<Item = SqlResult<Option<Datum>>> + use<>> {
    let mut rows = Vec::new();
    for value in all(s, call, zoned)? {
        rows.push(Ok(Some(value.to_datum(s)?)));
    }
    Ok(rows.into_iter())
}

fn first(s: &mut Session, call: &FnCall<'_>, zoned: bool) -> SqlResult<Option<Datum>> {
    let found = all(s, call, zoned)?;
    found.first().map(|value| value.to_datum(s)).transpose()
}
