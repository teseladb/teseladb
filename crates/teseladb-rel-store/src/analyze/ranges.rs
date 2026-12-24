//! Translated from utils/adt/rangetypes_typanalyze.c of the reference (see NOTICE): the bounds and the lengths of the
//! ranges of a column.

use std::slice;

use teseladb_rel_catalog::known::FLOAT8_LESS_OPERATOR;
use teseladb_rel_catalog::lsyscache::get_base_type;
use teseladb_rel_core::ids::pg_statistic as st;
use teseladb_rel_core::ids::pg_type::{FLOAT8OID, TYPTYPE_MULTIRANGE};
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::{Datum, Oid, Session, SqlError, SqlResult};
use teseladb_rel_data::multirange::Multirange;
use teseladb_rel_data::range::{Bound, Range, RangeInfo, multirange_info, range_info};

use super::column::{Column, SHORT, Slot, Stats, Values};
use super::standard::{all_distinct, spread};
use crate::index::order::sort;

/// How far the ends of a range are: a type that cannot say it gives the same length to all.
fn length(s: &mut Session, info: &RangeInfo, lower: &Bound, upper: &Bound) -> SqlResult<f64> {
    let (Some(from), Some(to)) = (&lower.value, &upper.value) else { return Ok(f64::INFINITY) };
    if !info.subdiff.is_valid() {
        return Ok(1.0);
    }
    let length = s.call(info.subdiff, info.collation, &[Some(to.clone()), Some(from.clone())])?;
    let null = || SqlError::internal(format!("function {} returned NULL", info.subdiff));
    length.ok_or_else(null)?.as_f64()
}

/// The bytes of some bounds in the reference after those of `at`: each one with its alignment.
fn after<'a>(layout: ElementLayout, at: usize, bounds: impl Iterator<Item = &'a Bound>) -> usize {
    bounds.flat_map(|bound| &bound.value).fold(at, |at, value| {
        let align = usize::from(layout.align);
        match (layout.length, value) {
            (-1, Datum::Bytes(bytes)) if bytes.len() < SHORT => at + 1 + bytes.len(),
            (-1, Datum::Bytes(bytes)) => at.next_multiple_of(align) + 4 + bytes.len(),
            (length, _) => at.next_multiple_of(align) + usize::from(length.unsigned_abs()),
        }
    })
}

/// The bytes a range or a multirange of the reference takes in a row.
fn width(layout: ElementLayout, ranges: &[Range], several: bool) -> f64 {
    let bounds = ranges.iter().filter(|r| !r.empty).flat_map(|r| [&r.lower, &r.upper]);
    let whole = if several {
        // Where each range starts, but the first, and the flags of each one go before the bounds.
        let before = 12 + ranges.len().saturating_sub(1) * 4 + ranges.len();
        after(layout, before.next_multiple_of(layout.align.into()), bounds)
    } else {
        after(layout, 8, bounds) + 1
    };
    (if whole - 3 > SHORT { whole } else { whole - 3 }) as f64
}

/// `compute_range_stats`, when some range is not null.
pub fn compute(s: &mut Session, column: &Column, values: &Values<'_>) -> SqlResult<Stats> {
    let base = get_base_type(s, column.info.oid)?;
    let several = s.type_info(base)?.kind == TYPTYPE_MULTIRANGE;
    let info = if several { multirange_info(s, base)? } else { range_info(s, base)? };
    let (mut lowers, mut uppers, mut lengths) = (Vec::new(), Vec::new(), Vec::new());
    let (mut present, mut total) = (0usize, 0.0);
    for value in values.values.iter().flatten() {
        s.check()?;
        present += 1;
        // A multirange counts as what goes from its first bound to its last.
        let ends = if several {
            let ranges = Multirange::from_datum(value, &info)?.ranges;
            total += width(info.layout, &ranges, true);
            let mut ranges = ranges.into_iter();
            ranges.next().map(|first| {
                let upper = ranges.next_back().map_or(first.upper, |last| last.upper);
                (first.lower, upper)
            })
        } else {
            let range = Range::from_datum(value, &info)?;
            total += width(info.layout, slice::from_ref(&range), false);
            (!range.empty).then_some((range.lower, range.upper))
        };
        let Some((lower, upper)) = ends else { continue };
        lengths.push(length(s, &info, &lower, &upper)?);
        lowers.push(lower);
        uppers.push(upper);
    }
    let rows = values.values.len();
    let null_fraction = ((rows - present) as f64 / rows as f64) as f32;
    let filled = lengths.len();
    let target = column.target as usize;
    let bins = if filled > target { target + 1 } else { filled };
    let mut slots = Vec::new();
    let mut spans = Vec::new();
    if filled >= 2 {
        let mut by = |a: &Bound, b: &Bound| info.compare_bounds(s, a, b);
        let lowers = sort(lowers, &mut by)?;
        let uppers = sort(uppers, &mut by)?;
        let mut bounds = Vec::with_capacity(bins);
        for i in spread(filled, bins) {
            let range = info.make(s, lowers[i].clone(), uppers[i].clone())?;
            bounds.push(range.to_datum(&info)?);
        }
        let layout = s.type_info(info.type_oid)?.layout;
        slots.push(Slot {
            kind: st::STATISTIC_KIND_BOUNDS_HISTOGRAM as i16,
            values: Some((info.type_oid, layout, bounds)),
            ..Slot::default()
        });
        lengths.sort_unstable_by(f64::total_cmp);
        spans = spread(filled, bins).map(|i| Datum::Float8(lengths[i])).collect();
    }
    let layout = s.type_info(FLOAT8OID)?.layout;
    slots.push(Slot {
        kind: st::STATISTIC_KIND_RANGE_LENGTH_HISTOGRAM as i16,
        operator: FLOAT8_LESS_OPERATOR,
        collation: Oid::INVALID,
        numbers: Some(vec![((present - filled) as f64 / present as f64) as f32]),
        values: Some((FLOAT8OID, layout, spans)),
    });
    Ok(Stats {
        null_fraction,
        width: column.mean_width(total, present),
        distinct: all_distinct(null_fraction),
        slots,
    })
}
