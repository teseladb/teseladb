//! The functions that take rows apart, and that of a trigger.

use teseladb_rel_catalog::lsyscache::{format_type_be, get_type_output_info};
use teseladb_rel_core::fmgr::PgFn;
use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::record::{self, Record, deform};
use teseladb_rel_core::trigger::TriggerData;
use teseladb_rel_core::{Datum, FnCall, Oid, Session, SqlError};

use crate::Given;

pub(crate) const FUNCTIONS: &[(&str, PgFn)] = &[
    ("overpaid", overpaid),
    ("trigger_return_old", return_old),
    // A value never points at another here: a row whose values do is the same row.
    ("make_tuple_indirect", |_, call| Ok(Some(call.arg(0)?.clone()))),
    ("make_tuple_unversioned", without_version),
    ("expanded_record_identity", identity),
    ("expanded_record_info", info),
    ("expanded_record_field_text", field_text),
];

/// Where the version of the layout is in the bytes of a row.
const VERSION: std::ops::Range<usize> = 12..20;

/// What an employee may earn at most.
const FAIR_SALARY: i32 = 699;

fn overpaid(s: &mut Session, call: &mut FnCall<'_>) -> Given {
    let (desc, row) = deform(s, call.arg(0)?)?;
    let salary = desc.attributes.iter().position(|a| !a.dropped && &*a.name == "salary");
    let salary = salary.ok_or_else(|| SqlError::internal("attribute \"salary\" does not exist"))?;
    let salary = row.0[salary].as_ref().map(Datum::as_i32).transpose()?;
    Ok(salary.map(|salary| (salary > FAIR_SALARY).into()))
}

fn return_old(_: &mut Session, call: &mut FnCall<'_>) -> Given {
    let data = call.state.context.clone().and_then(|c| c.downcast::<TriggerData>().ok());
    let data =
        data.ok_or_else(|| SqlError::internal("trigger_return_old: not fired by trigger manager"))?;
    data.result.borrow_mut().clone_from(&data.row);
    Ok(None)
}

/// A row as if no version of its type had made it, which is that of the types that never changed.
fn without_version(s: &mut Session, call: &mut FnCall<'_>) -> Given {
    let of = call.info.arg_types.first().copied().unwrap_or(Oid::INVALID);
    if of != pg_type::RECORDOID && s.type_info(of)?.kind != pg_type::TYPTYPE_COMPOSITE {
        return Err(SqlError::internal("argument must be of a composite type"));
    }
    let mut row = call.arg_bytes(0)?.to_vec();
    let version =
        row.get_mut(VERSION).ok_or_else(|| SqlError::internal("a row does not have its size"))?;
    version.fill(0);
    Ok(Some(row.into()))
}

/// The same row, taken apart and made again.
fn identity(s: &mut Session, call: &mut FnCall<'_>) -> Given {
    let (desc, row) = deform(s, call.arg(0)?)?;
    record::form(s, &desc, row).map(Some)
}

fn info(s: &mut Session, call: &mut FnCall<'_>) -> Given {
    let (_, of, modifier) = Record::header(call.arg(0)?)?;
    let columns = deform(s, call.arg(0)?)?.0.len();
    let name = format_type_be(s, of)?;
    let is_default = if modifier == -1 { "yes" } else { "no" };
    let text = format!("type {name}, typmod is default: {is_default}, natts {columns}");
    Ok(Some(text.into()))
}

fn field_text(s: &mut Session, call: &mut FnCall<'_>) -> Given {
    let (desc, mut row) = deform(s, call.arg(0)?)?;
    let field = call.arg_i32(1)?;
    let at = usize::try_from(field).ok().and_then(|f| f.checked_sub(1));
    let Some((at, column)) = at.and_then(|at| Some((at, desc.attributes.get(at)?))) else {
        return Err(SqlError::internal(format!("field number {field} out of range")));
    };
    let Some(value) = row.0[at].take() else { return Ok(None) };
    let (output, _) = get_type_output_info(s, column.type_oid)?;
    s.call(output, Oid::INVALID, &[Some(value)])
}
