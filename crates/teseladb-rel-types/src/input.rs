//! Translated from the part of utils/adt/misc.c of the reference (see NOTICE) that asks whether a text is a value of a type
//! (029 FR-010).

use teseladb_rel_core::fmgr::FnState;
use teseladb_rel_core::functions::{F_REGTYPEIN, F_TO_REGTYPEMOD};
use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::{
    Attribute, Datum, FnCall, FnTable, Oid, Row, Session, SqlError, SqlResult, TupleDesc, record,
    states,
};

use crate::support::{Ret, call_cache, get, ok};

/// The type of a call site.
#[derive(Clone, Default)]
struct Input {
    name: String,
    type_oid: Oid,
    type_mod: i32,
}

/// The type and the modifier that a text names.
fn named(s: &mut Session, name: &str) -> SqlResult<Input> {
    let args = [Some(name.into())];
    // It gives a null when there is no such type, and `regtypein`, which would also take a number, the error.
    let type_mod = s.call(F_TO_REGTYPEMOD, Oid::INVALID, &args)?;
    let type_oid = s.call(F_REGTYPEIN, Oid::INVALID, &args)?;
    match (type_oid, type_mod) {
        (Some(type_oid), Some(type_mod)) => Ok(Input {
            name: name.to_owned(),
            type_oid: type_oid.as_oid()?,
            type_mod: type_mod.as_i32()?,
        }),
        _ => {
            Err(SqlError::new(states::UNDEFINED_OBJECT, format!("type \"{name}\" does not exist")))
        }
    }
}

/// Calls the input function of a type: the value, or the error that it leaves to who calls it.
pub fn read(
    s: &mut Session,
    text: &str,
    type_oid: Oid,
    type_mod: i32,
) -> SqlResult<Result<Option<Datum>, SqlError>> {
    let of = s.type_info(type_oid)?;
    let element = if of.element.is_valid() { of.element } else { type_oid };
    let args = [Some(text.into()), Some(element.into()), Some(type_mod.into())];
    let info = s.function(of.io[0])?;
    let mut state = FnState { soft_error: Some(None), ..FnState::default() };
    let given = info.arg_types.len().min(args.len());
    let value = s.invoke(&mut FnCall {
        args: &args[..given],
        collation: Oid::INVALID,
        info: &info,
        state: &mut state,
    })?;
    Ok(state.soft_error.flatten().map_or(Ok(value), Err))
}

/// What is wrong with a text as a value of a type, if something is.
fn fault(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<SqlError>> {
    let (text, name): (&str, &str) = (get(c.args, 0)?, get(c.args, 1)?);
    let known = call_cache(c, Input::default)?;
    if !known.type_oid.is_valid() || known.name != name {
        *known = named(s, name)?;
    }
    let (type_oid, type_mod) = (known.type_oid, known.type_mod);
    Ok(read(s, text, type_oid, type_mod)?.err())
}

fn error_info(s: &mut Session, c: &mut FnCall<'_>) -> Ret {
    let columns = ["message", "detail", "hint", "sql_error_code"];
    let cells = fault(s, c)?.map_or([None, None, None, None], |e| {
        let code = e.code.as_str().to_owned();
        [Some(e.message), e.fields.detail, e.fields.hint, Some(code)]
    });
    let column = |n: &str| Attribute::new(n, pg_type::TEXTOID, -1, Oid::INVALID);
    let desc = record::bless(s, &TupleDesc::new(columns.into_iter().map(column).collect()));
    record::form(s, &desc, Row(cells.into_iter().map(|c| c.map(Datum::from)).collect())).map(Some)
}

pub(crate) fn register(table: &mut FnTable) {
    table.add(&[
        ("pg_input_is_valid", |s, c| ok(fault(s, c)?.is_none())),
        ("pg_input_error_info", error_info),
    ]);
}
