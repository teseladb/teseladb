//! The order of an index whose class compares with a function of a user: its keys do not have it, so the rows are put in
//! order when they are read.

use std::cmp::Ordering;

use teseladb_rel_core::{Datum, Session, SqlResult};

use crate::key::KeyColumn;
use crate::scan::condition::compare;

/// Compares two keys as the index orders them.
pub fn compare_keys(
    s: &mut Session,
    columns: &[KeyColumn],
    a: &[Option<Datum>],
    b: &[Option<Datum>],
) -> SqlResult<Ordering> {
    for (column, (a, b)) in columns.iter().zip(a.iter().zip(b)) {
        let order = match (a, b) {
            (None, None) => Ordering::Equal,
            (None, Some(_)) if column.nulls_first => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (Some(_), None) if column.nulls_first => Ordering::Greater,
            (Some(_), None) => Ordering::Less,
            (Some(a), Some(b)) => {
                let order = compare(s, column, a, b)?;
                if column.descending { order.reverse() } else { order }
            }
        };
        if order.is_ne() {
            return Ok(order);
        }
    }
    Ok(Ordering::Equal)
}

/// Sorts with a comparison that can fail. Equal values stay in the order they had.
pub fn sort<T>(
    values: Vec<T>,
    compare: &mut dyn FnMut(&T, &T) -> SqlResult<Ordering>,
) -> SqlResult<Vec<T>> {
    let mut runs: Vec<Vec<T>> = values.into_iter().map(|v| vec![v]).collect();
    while runs.len() > 1 {
        let mut next = Vec::with_capacity(runs.len().div_ceil(2));
        let mut pairs = runs.into_iter();
        while let Some(left) = pairs.next() {
            next.push(match pairs.next() {
                Some(right) => merge(left, right, compare)?,
                None => left,
            });
        }
        runs = next;
    }
    Ok(runs.pop().unwrap_or_default())
}

fn merge<T>(
    left: Vec<T>,
    right: Vec<T>,
    compare: &mut dyn FnMut(&T, &T) -> SqlResult<Ordering>,
) -> SqlResult<Vec<T>> {
    let mut out = Vec::with_capacity(left.len() + right.len());
    let (mut left, mut right) = (left.into_iter().peekable(), right.into_iter().peekable());
    while let (Some(a), Some(b)) = (left.peek(), right.peek()) {
        let from_left = compare(a, b)?.is_le();
        out.extend(if from_left { left.next() } else { right.next() });
    }
    out.extend(left);
    out.extend(right);
    Ok(out)
}
