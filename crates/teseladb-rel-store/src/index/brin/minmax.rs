//! Translated from access/brin/brin_minmax.c of the reference (see NOTICE): the least and the most of the values.

use teseladb_rel_core::index_support::{BrinAdd, BrinConsistent, BrinOpcInfo, context};
use teseladb_rel_core::{Datum, FnCall, FnTable, Oid, Session, SqlResult};

use super::unknown;
use crate::key::corrupted;

type Result = SqlResult<Option<Datum>>;

/// The strategies of a B-tree.
pub mod by {
    /// `<`
    pub const LESS: u16 = 1;
    /// `<=`
    pub const LESS_EQUAL: u16 = 2;
    /// `=`
    pub const EQUAL: u16 = 3;
    /// `>=`
    pub const GREATER_EQUAL: u16 = 4;
    /// `>`
    pub const GREATER: u16 = 5;
}

/// Calls an operator that gives a boolean; a null is a no.
pub fn holds(
    s: &mut Session,
    function: Oid,
    collation: Oid,
    a: &Datum,
    b: &Datum,
) -> SqlResult<bool> {
    let answer = s.call(function, collation, &[Some(a.clone()), Some(b.clone())])?;
    answer.map_or(Ok(false), |a| a.as_bool())
}

fn info(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    let of = c.arg(0)?.as_oid()?;
    let call = context::<BrinOpcInfo>(c)?;
    *call.set() = BrinOpcInfo { stored: vec![of, of], regular_nulls: true };
    Ok(None)
}

fn pair(values: &[Option<Datum>]) -> SqlResult<(Datum, Datum)> {
    match values {
        [Some(least), Some(most)] => Ok((least.clone(), most.clone())),
        _ => Err(corrupted("a summary of an index")),
    }
}

/// Makes room between the ends for two values more, of which the first is not over the second.
fn widen(s: &mut Session, c: &FnCall<'_>, least_new: Datum, most_new: Datum) -> SqlResult<bool> {
    let call = context::<BrinAdd>(c)?;
    let (of, class) = (call.get().type_oid, call.get().class.clone());
    let (least, most) = pair(&call.get().column.values)?;
    let mut changed = false;
    let less = class.operator(s, (of, of), by::LESS)?;
    if holds(s, less, c.collation, &least_new, &least)? {
        call.set().column.values[0] = Some(least_new);
        changed = true;
    }
    let greater = class.operator(s, (of, of), by::GREATER)?;
    if holds(s, greater, c.collation, &most_new, &most)? {
        call.set().column.values[1] = Some(most_new);
        changed = true;
    }
    Ok(changed)
}

fn add_value(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    let new = c.arg(2)?.clone();
    let call = context::<BrinAdd>(c)?;
    if call.get().column.all_nulls {
        let mut call = call.set();
        call.column.values = vec![Some(new.clone()), Some(new)];
        call.column.all_nulls = false;
        return Ok(Some(true.into()));
    }
    drop(call);
    Ok(Some(widen(s, c, new.clone(), new)?.into()))
}

fn union(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    let call = context::<BrinAdd>(c)?;
    let (least, most) = pair(&call.get().other.values)?;
    drop(call);
    widen(s, c, least, most)?;
    Ok(None)
}

fn consistent(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    let call = context::<BrinConsistent>(c)?;
    let (class, of, keys) =
        (call.get().class.clone(), call.get().type_oid, call.get().keys.clone());
    let (least, most) = pair(&call.get().column.values)?;
    for key in keys.iter() {
        let Some(value) = &key.argument else { continue };
        let tests: &[(u16, &Datum)] = match key.strategy {
            by::LESS | by::LESS_EQUAL => &[(key.strategy, &least)],
            by::EQUAL => &[(by::LESS_EQUAL, &least), (by::GREATER_EQUAL, &most)],
            by::GREATER_EQUAL | by::GREATER => &[(key.strategy, &most)],
            other => return Err(unknown(other)),
        };
        for (strategy, end) in tests {
            let function = class.operator(s, (of, key.subtype), *strategy)?;
            if !holds(s, function, key.collation, end, value)? {
                return Ok(Some(false.into()));
            }
        }
    }
    Ok(Some(true.into()))
}

/// Registers the functions.
pub fn register(table: &mut FnTable) {
    table.add(&[
        ("brin_minmax_opcinfo", info),
        ("brin_minmax_add_value", add_value),
        ("brin_minmax_consistent", consistent),
        ("brin_minmax_union", union),
    ]);
}
