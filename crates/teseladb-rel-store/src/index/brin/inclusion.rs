//! Translated from access/brin/brin_inclusion.c of the reference (see NOTICE): a value that holds all of the others.

use teseladb_rel_core::ids::pg_type::BOOLOID;
use teseladb_rel_core::index_support::{BrinAdd, BrinClass, BrinConsistent, BrinOpcInfo, context};
use teseladb_rel_core::{Datum, FnCall, FnTable, Oid, Session, SqlResult};

use super::minmax::holds;
use super::{lacks, unknown};
use crate::key::corrupted;

type Result = SqlResult<Option<Datum>>;

/// The functions the class adds.
const MERGE: usize = 11;
const MERGEABLE: usize = 12;
const CONTAINS: usize = 13;
const EMPTY: usize = 14;

/// The strategies of the R-tree.
mod by {
    pub use crate::index::geometry::strategy::*;
    pub const CONTAINS_ELEMENT: u16 = 16;
    pub const ADJACENT: u16 = 17;
    pub const EQUAL: u16 = 18;
    pub const LESS: u16 = 20;
    pub const LESS_EQUAL: u16 = 21;
    pub const GREATER: u16 = 22;
    pub const GREATER_EQUAL: u16 = 23;
    pub const SUB: u16 = 24;
    pub const SUB_EQUAL: u16 = 25;
    pub const SUPER: u16 = 26;
    pub const SUPER_EQUAL: u16 = 27;
}

fn info(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    let of = c.arg(0)?.as_oid()?;
    let call = context::<BrinOpcInfo>(c)?;
    *call.set() = BrinOpcInfo { stored: vec![of, BOOLOID, BOOLOID], regular_nulls: true };
    Ok(None)
}

/// A summary: the value that holds the others, whether some could not be put together and whether one was empty.
struct Known {
    union: Datum,
    unmergeable: bool,
    empty: bool,
}

impl Known {
    fn read(values: &[Option<Datum>]) -> SqlResult<Known> {
        let [Some(union), Some(unmergeable), Some(empty)] = values else {
            return Err(corrupted("a summary of an index"));
        };
        Ok(Known {
            union: union.clone(),
            unmergeable: unmergeable.as_bool()?,
            empty: empty.as_bool()?,
        })
    }

    fn write(self) -> Vec<Option<Datum>> {
        vec![Some(self.union), Some(self.unmergeable.into()), Some(self.empty.into())]
    }
}

/// Puts two values together; `None` when they cannot be.
fn join(
    s: &mut Session,
    class: &BrinClass,
    (collation, attribute): (Oid, i16),
    a: &Datum,
    b: &Datum,
) -> SqlResult<Option<Datum>> {
    if let Some(mergeable) = class.function(MERGEABLE)
        && !holds(s, mergeable, collation, a, b)?
    {
        return Ok(None);
    }
    let merge = class.function(MERGE).ok_or_else(|| lacks(MERGE, attribute))?;
    let merged = s.call(merge, collation, &[Some(a.clone()), Some(b.clone())])?;
    merged.map(Some).ok_or_else(|| corrupted("a summary of an index"))
}

fn add_value(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    let new = c.arg(2)?.clone();
    let call = context::<BrinAdd>(c)?;
    let (class, first) = (call.get().class.clone(), call.get().column.all_nulls);
    let mut known = if first {
        Known { union: new.clone(), unmergeable: false, empty: false }
    } else {
        Known::read(&call.get().column.values)?
    };
    let place = (c.collation, call.get().column.attribute);
    let changed = if known.unmergeable {
        false
    } else if let Some(empty) = class.function(EMPTY)
        && s.call(empty, c.collation, &[Some(new.clone())])?.map_or(Ok(false), |e| e.as_bool())?
    {
        !std::mem::replace(&mut known.empty, true)
    } else if first {
        true
    } else if let Some(contains) = class.function(CONTAINS)
        && holds(s, contains, c.collation, &known.union, &new)?
    {
        false
    } else {
        match join(s, &class, place, &known.union, &new)? {
            Some(union) => known.union = union,
            None => known.unmergeable = true,
        }
        true
    };
    if changed || first {
        let mut call = call.set();
        call.column.values = known.write();
        call.column.all_nulls = false;
    }
    Ok(Some((changed || first).into()))
}

fn union(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    let call = context::<BrinAdd>(c)?;
    let mut a = Known::read(&call.get().column.values)?;
    let b = Known::read(&call.get().other.values)?;
    let (class, place) = (call.get().class.clone(), (c.collation, call.get().column.attribute));
    a.empty |= b.empty;
    if !a.unmergeable {
        let joined = if b.unmergeable { None } else { join(s, &class, place, &a.union, &b.union)? };
        match joined {
            Some(union) => a.union = union,
            None => a.unmergeable = true,
        }
    }
    call.set().column.values = a.write();
    Ok(None)
}

fn consistent(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    let call = context::<BrinConsistent>(c)?;
    let (class, of, keys) =
        (call.get().class.clone(), call.get().type_oid, call.get().keys.clone());
    let known = Known::read(&call.get().column.values)?;
    if known.unmergeable {
        return Ok(Some(true.into()));
    }
    for key in keys.iter() {
        let Some(query) = &key.argument else { continue };
        let mut test = |strategy: u16| {
            let function = class.operator(s, (of, key.subtype), strategy)?;
            holds(s, function, key.collation, &known.union, query)
        };
        let met = match key.strategy {
            // Those of place are the opposite of the opposite one. None is met by an empty value.
            by::LEFT => !test(by::OVER_RIGHT)?,
            by::OVER_LEFT => !test(by::RIGHT)?,
            by::OVER_RIGHT => !test(by::LEFT)?,
            by::RIGHT => !test(by::OVER_LEFT)?,
            by::BELOW => !test(by::OVER_ABOVE)?,
            by::OVER_BELOW => !test(by::ABOVE)?,
            by::OVER_ABOVE => !test(by::BELOW)?,
            by::ABOVE => !test(by::OVER_BELOW)?,
            by::OVERLAP | by::CONTAINS | by::CONTAINS_ELEMENT | by::SUB | by::SUB_EQUAL => {
                test(key.strategy)?
            }
            // Some can be inside although all of them are not, and an empty one is inside any.
            by::CONTAINED | by::SUPER | by::SUPER_EQUAL => test(by::OVERLAP)? || known.empty,
            by::ADJACENT => test(by::OVERLAP)? || test(by::ADJACENT)?,
            // An empty one is less than the others.
            by::LESS | by::LESS_EQUAL => !test(by::RIGHT)? || known.empty,
            by::SAME | by::EQUAL => test(by::CONTAINS)? || known.empty,
            by::GREATER_EQUAL => !test(by::LEFT)? || known.empty,
            by::GREATER => !test(by::LEFT)?,
            other => return Err(unknown(other)),
        };
        if !met {
            return Ok(Some(false.into()));
        }
    }
    Ok(Some(true.into()))
}

/// Registers the functions.
pub fn register(table: &mut FnTable) {
    table.add(&[
        ("brin_inclusion_opcinfo", info),
        ("brin_inclusion_add_value", add_value),
        ("brin_inclusion_consistent", consistent),
        ("brin_inclusion_union", union),
    ]);
}
