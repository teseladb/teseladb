//! The functions of multiranges, and those of a range and a multirange.

use std::cmp::Ordering;
use std::rc::Rc;

use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::{Datum, FnCall, FnTable, Session, SqlError, SqlResult, states};

use super::{Multirange, ops, take_apart};
use crate::array;
use crate::range::{self, Bound, Range, RangeInfo, multirange_info, type_of};
use crate::support::next_of;

pub(super) fn register(table: &mut FnTable) {
    table.add(&[
        ("multirange_constructor0", |s, c| build(s, c, vec![])),
        ("multirange_constructor1", constructor1),
        ("multirange_constructor2", constructor2),
        ("multirange_union", multirange_union),
        ("multirange_minus", |s, c| joined(s, c, ops::minus)),
        ("multirange_minus_multi", minus_multi),
        ("multirange_intersect", |s, c| joined(s, c, ops::intersect)),
        ("multirange_lower", |s, c| one(s, c, |b, _| b.value)),
        ("multirange_upper", |s, c| one(s, c, |_, b| b.value)),
        ("multirange_empty", |s, c| Ok(Some(take_apart(s, c.arg(0)?)?.1.ranges.is_empty().into()))),
        ("multirange_lower_inc", |s, c| flag(s, c, |b, _| b.inclusive)),
        ("multirange_upper_inc", |s, c| flag(s, c, |_, b| b.inclusive)),
        ("multirange_lower_inf", |s, c| flag(s, c, |b, _| b.value.is_none())),
        ("multirange_upper_inf", |s, c| flag(s, c, |_, b| b.value.is_none())),
        ("multirange_contains_elem", |s, c| contains_value(s, c, 0, 1)),
        ("elem_contained_by_multirange", |s, c| contains_value(s, c, 1, 0)),
        ("multirange_contains_range", |s, c| {
            test(s, c, |s, t, a, b| ops::contains_range(s, t, a, &b[0]))
        }),
        ("range_contained_by_multirange", |s, c| {
            test(s, c, |s, t, a, b| ops::contains_range(s, t, b, &a[0]))
        }),
        ("range_contains_multirange", |s, c| {
            test(s, c, |s, t, a, b| ops::range_contains(s, t, &a[0], b))
        }),
        ("multirange_contained_by_range", |s, c| {
            test(s, c, |s, t, a, b| ops::range_contains(s, t, &b[0], a))
        }),
        ("multirange_contains_multirange", |s, c| test(s, c, ops::contains)),
        ("multirange_contained_by_multirange", |s, c| test(s, c, flip(ops::contains))),
        ("multirange_eq", |s, c| same(s, c, ops::equal)),
        ("multirange_ne", |s, c| same(s, c, |s, t, a, b| Ok(!ops::equal(s, t, a, b)?))),
        ("range_overlaps_multirange", |s, c| {
            test(s, c, |s, t, a, b| ops::overlaps_range(s, t, b, &a[0]))
        }),
        ("multirange_overlaps_range", |s, c| {
            test(s, c, |s, t, a, b| ops::overlaps_range(s, t, a, &b[0]))
        }),
        ("multirange_overlaps_multirange", |s, c| test(s, c, ops::overlaps)),
        ("range_overleft_multirange", |s, c| test(s, c, ops::ends_within)),
        ("multirange_overleft_range", |s, c| test(s, c, ops::ends_within)),
        ("multirange_overleft_multirange", |s, c| test(s, c, ops::ends_within)),
        ("range_overright_multirange", |s, c| test(s, c, ops::starts_within)),
        ("multirange_overright_range", |s, c| test(s, c, ops::starts_within)),
        ("multirange_overright_multirange", |s, c| test(s, c, ops::starts_within)),
        ("range_before_multirange", |s, c| test(s, c, ops::is_before)),
        ("multirange_before_range", |s, c| test(s, c, ops::is_before)),
        ("multirange_before_multirange", |s, c| test(s, c, ops::is_before)),
        ("range_after_multirange", |s, c| test(s, c, flip(ops::is_before))),
        ("multirange_after_range", |s, c| test(s, c, flip(ops::is_before))),
        ("multirange_after_multirange", |s, c| test(s, c, flip(ops::is_before))),
        ("range_adjacent_multirange", |s, c| test(s, c, adjacent)),
        ("multirange_adjacent_range", |s, c| test(s, c, adjacent)),
        ("multirange_adjacent_multirange", |s, c| test(s, c, adjacent)),
        ("multirange_cmp", |s, c| ordered(s, c, |o| (o as i32).into())),
        ("multirange_lt", |s, c| ordered(s, c, |o| o.is_lt().into())),
        ("multirange_le", |s, c| ordered(s, c, |o| o.is_le().into())),
        ("multirange_ge", |s, c| ordered(s, c, |o| o.is_ge().into())),
        ("multirange_gt", |s, c| ordered(s, c, |o| o.is_gt().into())),
        ("range_merge_from_multirange", merge),
        ("multirange_unnest", unnest),
        ("hash_multirange", hash),
        ("hash_multirange_extended", hash_extended),
    ]);
}

fn null_member() -> SqlError {
    SqlError::internal("multirange values cannot contain null members")
}

fn check_type(info: &RangeInfo, given: teseladb_rel_core::Oid) -> SqlResult<()> {
    if given == info.type_oid {
        return Ok(());
    }
    Err(SqlError::internal(format!("type {given} does not match constructor type")))
}

fn build(s: &mut Session, call: &mut FnCall<'_>, ranges: Vec<Range>) -> SqlResult<Option<Datum>> {
    let info = multirange_info(s, call.info.result_type)?;
    Multirange::new(s, &info, ranges)?.to_datum(&info).map(Some)
}

fn constructor1(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let info = multirange_info(s, call.info.result_type)?;
    let value = call.arg_opt(0).ok_or_else(null_member)?;
    check_type(&info, type_of(value)?)?;
    let range = Range::from_datum(value, &info)?;
    build(s, call, vec![range])
}

fn constructor2(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    if call.args.is_empty() {
        return build(s, call, vec![]);
    }
    let info = multirange_info(s, call.info.result_type)?;
    let value = call.arg_opt(0).ok_or_else(null_member)?;
    let (array, _): (Array, _) = array::take_apart(s, value)?;
    if array.lengths.len() > 1 {
        return Err(SqlError::new(
            states::CARDINALITY_VIOLATION,
            "multiranges cannot be constructed from multidimensional arrays",
        ));
    }
    check_type(&info, array.element)?;
    let mut ranges = Vec::with_capacity(array.values.len());
    for value in &array.values {
        let value = value
            .as_ref()
            .ok_or_else(|| SqlError::new(states::NULL_VALUE_NOT_ALLOWED, null_member().message))?;
        ranges.push(Range::from_datum(value, &info)?);
    }
    build(s, call, ranges)
}

/// The two arguments, each a multirange or a range, as lists of ranges.
fn pair(s: &mut Session, call: &FnCall<'_>) -> SqlResult<(Rc<RangeInfo>, Vec<Range>, Vec<Range>)> {
    let (a, b) = (call.arg(0)?, call.arg(1)?);
    let first = s.type_info(type_of(a)?)?.kind == pg_type::TYPTYPE_MULTIRANGE;
    let info = multirange_info(s, type_of(if first { a } else { b })?)?;
    let read = |value: &Datum| -> SqlResult<Vec<Range>> {
        if type_of(value)? == info.multirange {
            return Ok(Multirange::from_datum(value, &info)?.ranges);
        }
        if type_of(value)? != info.type_oid {
            return Err(SqlError::internal("range types do not match"));
        }
        Ok(vec![Range::from_datum(value, &info)?])
    };
    let (a, b) = (read(a)?, read(b)?);
    Ok((info, a, b))
}

type Ranges = [Range];

fn flip(
    operator: impl Fn(&mut Session, &RangeInfo, &Ranges, &Ranges) -> SqlResult<bool>,
) -> impl Fn(&mut Session, &RangeInfo, &Ranges, &Ranges) -> SqlResult<bool> {
    move |s, t, a, b| operator(s, t, b, a)
}

fn test(
    s: &mut Session,
    call: &mut FnCall<'_>,
    operator: impl Fn(&mut Session, &RangeInfo, &Ranges, &Ranges) -> SqlResult<bool>,
) -> SqlResult<Option<Datum>> {
    let (info, a, b) = pair(s, call)?;
    Ok(Some(operator(s, &info, &a, &b)?.into()))
}

fn check_same(call: &FnCall<'_>) -> SqlResult<()> {
    if type_of(call.arg(0)?)? == type_of(call.arg(1)?)? {
        return Ok(());
    }
    Err(SqlError::internal("multirange types do not match"))
}

fn same(
    s: &mut Session,
    call: &mut FnCall<'_>,
    operator: impl Fn(&mut Session, &RangeInfo, &Ranges, &Ranges) -> SqlResult<bool>,
) -> SqlResult<Option<Datum>> {
    check_same(call)?;
    test(s, call, operator)
}

fn ordered(
    s: &mut Session,
    call: &mut FnCall<'_>,
    result: impl Fn(Ordering) -> Datum,
) -> SqlResult<Option<Datum>> {
    check_same(call)?;
    let (info, a, b) = pair(s, call)?;
    Ok(Some(result(ops::compare(s, &info, &a, &b)?)))
}

fn adjacent(s: &mut Session, t: &RangeInfo, a: &Ranges, b: &Ranges) -> SqlResult<bool> {
    if a.iter().chain(b).any(|r| r.empty) {
        return Ok(false);
    }
    ops::adjacent(s, t, a, b)
}

fn joined(
    s: &mut Session,
    call: &mut FnCall<'_>,
    operator: impl Fn(&mut Session, &RangeInfo, &Ranges, &Ranges) -> SqlResult<Vec<Range>>,
) -> SqlResult<Option<Datum>> {
    let (info, a, b) = pair(s, call)?;
    let ranges = operator(s, &info, &a, &b)?;
    Multirange::new(s, &info, ranges)?.to_datum(&info).map(Some)
}

fn multirange_union(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    joined(s, call, |_, _, a, b| Ok([a, b].concat()))
}

fn minus_multi(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    next_of(call, |call| {
        let (info, a, b) = pair(s, call)?;
        let ranges = ops::minus(s, &info, &a, &b)?;
        let left = Multirange::new(s, &info, ranges)?;
        let some = if left.ranges.is_empty() { None } else { Some(left.to_datum(&info)?) };
        Ok(some.into_iter().map(|v| Ok(Some(v))))
    })
}

fn one(
    s: &mut Session,
    call: &mut FnCall<'_>,
    get: impl Fn(Bound, Bound) -> Option<Datum>,
) -> SqlResult<Option<Datum>> {
    let ranges = take_apart(s, call.arg(0)?)?.1.ranges;
    let ([first, ..], [.., last]) = (&ranges[..], &ranges[..]) else { return Ok(None) };
    Ok(get(first.lower.clone(), last.upper.clone()))
}

fn flag(
    s: &mut Session,
    call: &mut FnCall<'_>,
    get: impl Fn(Bound, Bound) -> bool,
) -> SqlResult<Option<Datum>> {
    let found = one(s, call, |a, b| Some(get(a, b).into()))?;
    Ok(Some(found.unwrap_or_else(|| false.into())))
}

fn contains_value(
    s: &mut Session,
    call: &mut FnCall<'_>,
    multirange: usize,
    value: usize,
) -> SqlResult<Option<Datum>> {
    let (info, found) = take_apart(s, call.arg(multirange)?)?;
    Ok(Some(ops::contains_value(s, &info, &found.ranges, call.arg(value)?)?.into()))
}

fn merge(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let (info, value) = take_apart(s, call.arg(0)?)?;
    value.span(s, &info)?.to_datum(&info).map(Some)
}

fn unnest(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    next_of(call, |call| {
        let (info, value) = take_apart(s, call.arg(0)?)?;
        Ok(value.ranges.into_iter().map(move |r| r.to_datum(&info).map(Some)))
    })
}

fn hash(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let (info, value) = take_apart(s, call.arg(0)?)?;
    let function = range::bound_hash(s, &info, false)?;
    let mut result = 1u32;
    for r in &value.ranges {
        let one = range::hash(s, &info, function, r)?;
        result = result.wrapping_mul(31).wrapping_add(one);
    }
    Ok(Some((result as i32).into()))
}

fn hash_extended(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let (info, value) = take_apart(s, call.arg(0)?)?;
    let function = range::bound_hash(s, &info, true)?;
    let mut result = 1u64;
    for r in &value.ranges {
        let one = range::hash_extended(s, &info, function, r, call.arg(1)?)?;
        result = result.wrapping_mul(31).wrapping_add(one);
    }
    Ok(Some((result as i64).into()))
}
