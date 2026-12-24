//! Translated from utils/adt/array_typanalyze.c of the reference (see NOTICE): the elements that come most in the arrays of
//! a column, and how many different ones an array has.

use std::collections::BTreeMap;

use teseladb_rel_catalog::lsyscache::{STATISTIC_NUM_SLOTS, get_base_element_type};
use teseladb_rel_catalog::typcache;
use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::pg_statistic as st;
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::{Datum, Oid, Session, SqlError, SqlResult};

use super::column::{Column, Slot, Stats, Values};
use super::elements::Elements;
use super::order;
use crate::key::KeyColumn;

/// The elements of the arrays of a column.
#[derive(Clone, Debug, PartialEq)]
pub struct Element {
    type_oid: Oid,
    layout: ElementLayout,
    equal: Oid,
    by: KeyColumn,
}

impl Element {
    /// Those of a type of arrays; `None` when they have no equality, no order or no hash.
    pub fn of(s: &mut Session, array: Oid, collation: Oid) -> SqlResult<Option<Element>> {
        let type_oid = get_base_element_type(s, array)?;
        if !type_oid.is_valid() {
            let text = format!("array_typanalyze was invoked for non-array type {array}");
            return Err(SqlError::internal(text));
        }
        let can = typcache::lookup(s, type_oid)?;
        if ![can.eq_opr, can.cmp_proc, can.hash_proc].iter().all(|o| o.is_valid()) {
            return Ok(None);
        }
        let layout = s.type_info(type_oid)?.layout;
        let by = KeyColumn::resolve(s, type_oid, Oid::INVALID, collation, 0)?;
        Ok(Some(Element { type_oid, layout, equal: can.eq_opr, by }))
    }
}

/// `compute_array_stats`: adds the kinds of the elements to the statistics of the arrays.
pub fn compute(
    s: &mut Session,
    column: &Column,
    element: &Element,
    values: &Values<'_>,
    mut stats: Stats,
) -> SqlResult<Stats> {
    let mut arrays = Vec::new();
    let mut with_null = 0i64;
    for value in values.values.iter().flatten().filter(|v| !values.is_wide(v)) {
        let all = Array::from_datum(value, element.layout)?.values;
        with_null += i64::from(all.iter().any(Option::is_none));
        arrays.push(all.into_iter().flatten().collect::<Vec<Datum>>());
    }
    if arrays.is_empty() {
        return Ok(stats);
    }
    if stats.slots.len() > STATISTIC_NUM_SLOTS as usize - 2 {
        return Err(SqlError::internal("insufficient pg_statistic slots for array stats"));
    }
    // A function of a user can only put them in order all together.
    let all = arrays.concat();
    let mut keys = order::keys(s, &element.by, &all)?.into_iter();
    let most = i64::from(column.target) * 10;
    let mut elements = Elements::new(most * 1000 / 7);
    let mut sizes: BTreeMap<i64, i64> = BTreeMap::new();
    for (row, array) in arrays.iter().enumerate() {
        let before = elements.count;
        for (value, key) in array.iter().zip(&mut keys) {
            elements.add(key, row, || value.clone());
        }
        *sizes.entry(elements.count - before).or_default() += 1;
    }
    let present = arrays.len() as f64;
    let count = elements.count;
    let common = elements.common(most as usize);
    let share = |rows: i64| (rows as f64 / present) as f32;
    let mut numbers: Vec<f32> = common.found.iter().map(|(_, rows)| share(*rows)).collect();
    numbers.extend([common.limits.0, common.limits.1, with_null].map(share));
    let found = common.found.into_iter().map(|(value, _)| value).collect();
    let slot = |kind: i32, numbers, values| Slot {
        kind: kind as i16,
        operator: element.equal,
        collation: column.collation,
        numbers: Some(numbers),
        values,
    };
    stats.slots.push(slot(
        st::STATISTIC_KIND_MCELEM,
        numbers,
        Some((element.type_oid, element.layout, found)),
    ));
    let mut histogram = histogram(&sizes, arrays.len() as i64, column.target.max(2).into());
    histogram.push((count as f64 / present) as f32);
    stats.slots.push(slot(st::STATISTIC_KIND_DECHIST, histogram, None));
    Ok(stats)
}

/// The numbers of different elements at `bins` places, as far from each other as they can be, from the least to the most.
fn histogram(sizes: &BTreeMap<i64, i64>, arrays: i64, bins: i64) -> Vec<f32> {
    let mut sizes = sizes.iter();
    let mut out = Vec::with_capacity(bins as usize + 1);
    let (mut size, mut left) = (0, 0);
    for _ in 0..bins {
        while left <= 0 {
            let Some((next, frequency)) = sizes.next() else { break };
            size = *next;
            left += frequency * (bins - 1);
        }
        out.push(size as f32);
        left -= arrays - 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sizes_go_from_the_least_to_the_most() {
        let sizes = BTreeMap::from([(1, 5), (2, 4), (9, 1)]);
        assert_eq!(histogram(&sizes, 10, 4), [1.0, 1.0, 2.0, 9.0]);
        assert_eq!(histogram(&BTreeMap::from([(3, 1)]), 1, 3), [3.0; 3]);
        let last = histogram(&BTreeMap::from([(0, 700), (7, 1)]), 701, 100);
        assert_eq!((last[98], last[99]), (0.0, 7.0));
    }
}
