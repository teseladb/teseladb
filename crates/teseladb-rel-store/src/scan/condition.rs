//! Whether a value meets a condition of a scan.

use std::cmp::Ordering;

use teseladb_rel_core::array::Array;
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::services::ScanKey;
use teseladb_rel_core::{Datum, Oid, Row, Session, SqlError, SqlResult};

use crate::key::KeyColumn;
use crate::table::Index;

/// The strategy of `=` in a B-tree.
pub const BTREE_EQUAL: u16 = 3;

/// The layout of the elements of an array. The types of the catalogs are known without asking them.
pub fn element_layout(s: &mut Session, element: Oid) -> SqlResult<ElementLayout> {
    match ElementLayout::builtin(element) {
        Some(layout) => Ok(layout),
        None => Ok(s.type_info(element)?.layout),
    }
}

/// Compares two values as a column orders them, without its direction.
pub fn compare(s: &mut Session, column: &KeyColumn, a: &Datum, b: &Datum) -> SqlResult<Ordering> {
    if !column.ordered() {
        let args = [Some(a.clone()), Some(b.clone())];
        let order = s.call(column.compare, column.collation, &args)?;
        let order = order.ok_or_else(|| {
            SqlError::internal(format!("function {} returned a null", column.compare))
        })?;
        return Ok(order.as_i32()?.cmp(&0));
    }
    let (mut left, mut right) = (Vec::new(), Vec::new());
    column.codec.encode(s, a, &mut left)?;
    column.codec.encode(s, b, &mut right)?;
    Ok(left.cmp(&right))
}

/// Whether a value meets a condition.
pub fn meets(
    s: &mut Session,
    column: &KeyColumn,
    key: &ScanKey,
    value: Option<&Datum>,
) -> SqlResult<bool> {
    let Some(argument) = &key.argument else {
        return Ok(value.is_none() == (key.strategy == 0));
    };
    let Some(value) = value else { return Ok(false) };
    if !key.any_of {
        return test(s, column, key, value, argument);
    }
    let layout = element_layout(s, key.subtype)?;
    for element in Array::from_datum(argument, layout)?.values.iter().flatten() {
        if test(s, column, key, value, element)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether a row of an index meets every condition by the functions of their operators.
pub fn all_hold(s: &mut Session, index: &Index, keys: &[ScanKey], row: &Row) -> SqlResult<bool> {
    let values = index.values(s, row, index.info.key_columns)?;
    for key in keys {
        let at = usize::try_from(key.column).ok().and_then(|n| n.checked_sub(1));
        let value = at.and_then(|at| values.get(at)).and_then(Option::as_ref);
        if !holds(s, key, value)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Whether a value meets a condition by the function of its operator, whatever the method of the index is.
pub fn holds(s: &mut Session, key: &ScanKey, value: Option<&Datum>) -> SqlResult<bool> {
    let Some(argument) = &key.argument else {
        return Ok(value.is_none() == (key.strategy == 0));
    };
    let Some(value) = value else { return Ok(false) };
    let args = [Some(value.clone()), Some(argument.clone())];
    s.call(key.function, key.collation, &args)?.map_or(Ok(false), |r| r.as_bool())
}

fn test(
    s: &mut Session,
    column: &KeyColumn,
    key: &ScanKey,
    value: &Datum,
    argument: &Datum,
) -> SqlResult<bool> {
    let by_bytes = column.ordered() && column.takes(key.subtype) || !key.function.is_valid();
    if by_bytes && (1..=5).contains(&key.strategy) {
        let order = compare(s, column, value, argument)?;
        return Ok(match key.strategy {
            1 => order.is_lt(),
            2 => order.is_le(),
            3 => order.is_eq(),
            4 => order.is_ge(),
            _ => order.is_gt(),
        });
    }
    let args = [Some(value.clone()), Some(argument.clone())];
    let result = s.call(key.function, key.collation, &args)?;
    result.map_or(Ok(false), |r| r.as_bool())
}
