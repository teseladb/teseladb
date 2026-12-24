//! The operators that compare and hash arrays.

use teseladb_rel_core::array::Array;
use teseladb_rel_core::{Datum, FnCall, FnTable, Oid, Session, SqlError, SqlResult, states};

use super::take_apart;
use crate::support::Func;
use crate::support::typcache::{need_cmp, need_eq, need_hash};

pub(super) fn register(table: &mut FnTable) {
    table.add(&[
        ("array_eq", |s, c| Ok(Some(equal(s, c)?.into()))),
        ("array_ne", |s, c| Ok(Some((!equal(s, c)?).into()))),
        ("array_lt", |s, c| Ok(Some((order(s, c)? < 0).into()))),
        ("array_gt", |s, c| Ok(Some((order(s, c)? > 0).into()))),
        ("array_le", |s, c| Ok(Some((order(s, c)? <= 0).into()))),
        ("array_ge", |s, c| Ok(Some((order(s, c)? >= 0).into()))),
        ("btarraycmp", |s, c| Ok(Some(order(s, c)?.into()))),
        ("array_larger", |s, c| {
            let first = order(s, c)? > 0;
            Ok(Some(c.arg(usize::from(!first))?.clone()))
        }),
        ("array_smaller", |s, c| {
            let first = order(s, c)? < 0;
            Ok(Some(c.arg(usize::from(!first))?.clone()))
        }),
        ("hash_array", hash_array),
        ("hash_array_extended", hash_array_extended),
        ("arrayoverlap", |s, c| contain(s, c, 0, 1, false)),
        ("arraycontains", |s, c| contain(s, c, 1, 0, true)),
        ("arraycontained", |s, c| contain(s, c, 0, 1, true)),
    ]);
}

fn both(s: &mut Session, call: &FnCall<'_>, a: usize, b: usize) -> SqlResult<(Array, Array)> {
    let (a, b) = (take_apart(s, call.arg(a)?)?.0, take_apart(s, call.arg(b)?)?.0);
    if a.element != b.element {
        return Err(SqlError::new(
            states::DATATYPE_MISMATCH,
            "cannot compare arrays of different element types",
        ));
    }
    Ok((a, b))
}

fn equal(s: &mut Session, call: &FnCall<'_>) -> SqlResult<bool> {
    let (a, b) = both(s, call, 0, 1)?;
    if a.lengths != b.lengths || a.lower != b.lower {
        return Ok(false);
    }
    let eq = need_eq(s, a.element)?;
    let mut eq = Func::new(s, eq)?;
    for pair in a.values.iter().zip(&b.values) {
        match pair {
            (None, None) => {}
            (Some(a), Some(b)) if eq.test(s, call.collation, a, b)? => {}
            _ => return Ok(false),
        }
    }
    Ok(true)
}

fn order(s: &mut Session, call: &FnCall<'_>) -> SqlResult<i32> {
    let (a, b) = both(s, call, 0, 1)?;
    compare(s, &a, &b, call.collation)
}

/// The order of two arrays of one type: by their elements, a null after any value, and then by their dimensions.
pub fn compare(s: &mut Session, a: &Array, b: &Array, collation: Oid) -> SqlResult<i32> {
    let cmp = need_cmp(s, a.element)?;
    let mut cmp = Func::new(s, cmp)?;
    for pair in a.values.iter().zip(&b.values) {
        let order = match pair {
            (None, None) => 0,
            (None, Some(_)) => 1,
            (Some(_), None) => -1,
            (Some(a), Some(b)) => cmp.compare(s, collation, a, b)?,
        };
        if order != 0 {
            return Ok(order.signum());
        }
    }
    let shape = (a.values.len().cmp(&b.values.len()))
        .then(a.lengths.len().cmp(&b.lengths.len()))
        .then_with(|| a.lengths.cmp(&b.lengths))
        .then_with(|| a.lower.cmp(&b.lower));
    Ok(shape as i32)
}

fn hash_array(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let (array, _) = take_apart(s, call.arg(0)?)?;
    let hash = need_hash(s, array.element, false)?;
    let mut hash = Func::new(s, hash)?;
    let mut result = 1u32;
    for value in array.values {
        let element = match value {
            Some(v) => hash.value(s, call.collation, &[Some(v)])?.as_i32()? as u32,
            None => 0,
        };
        result = result.wrapping_mul(31).wrapping_add(element);
    }
    Ok(Some((result as i32).into()))
}

fn hash_array_extended(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let (array, _) = take_apart(s, call.arg(0)?)?;
    let seed = call.arg(1)?;
    let hash = need_hash(s, array.element, true)?;
    let mut hash = Func::new(s, hash)?;
    let mut result = 1u64;
    for value in array.values {
        let element = match value {
            Some(v) => {
                hash.value(s, call.collation, &[Some(v), Some(seed.clone())])?.as_i64()? as u64
            }
            None => 0,
        };
        result = result.wrapping_mul(31).wrapping_add(element);
    }
    Ok(Some((result as i64).into()))
}

/// Whether all the elements of an array are in another, or any of them.
fn contain(
    s: &mut Session,
    call: &FnCall<'_>,
    a: usize,
    b: usize,
    all: bool,
) -> SqlResult<Option<Datum>> {
    let (a, b) = both(s, call, a, b)?;
    let eq = need_eq(s, a.element)?;
    let mut eq = Func::new(s, eq)?;
    for value in &a.values {
        let mut found = false;
        if let Some(value) = value {
            for other in b.values.iter().flatten() {
                found = eq.test(s, call.collation, value, other)?;
                if found {
                    break;
                }
            }
        }
        if found != all {
            return Ok(Some(found.into()));
        }
    }
    Ok(Some(all.into()))
}
