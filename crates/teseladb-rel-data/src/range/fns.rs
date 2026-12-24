//! The functions of ranges.

use std::cmp::Ordering;
use std::rc::Rc;

use teseladb_rel_core::{Datum, FnCall, FnTable, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_core::{functions as f, ids::pg_type};

use super::{Bound, Range, RangeInfo, ops, range_info, take_apart, type_of};
use crate::array::arg_type;
use crate::support::typcache::type_ops;
use crate::support::{format_type, next_of};

pub(super) fn register(table: &mut FnTable) {
    table.add(&[
        ("range_constructor2", constructor2),
        ("range_constructor3", constructor3),
        ("range_lower", |s, c| one(s, c, |r| r.lower.value)),
        ("range_upper", |s, c| one(s, c, |r| r.upper.value)),
        ("range_empty", |s, c| one(s, c, |r| Some(r.empty.into()))),
        ("range_lower_inc", |s, c| one(s, c, |r| Some(r.lower.inclusive.into()))),
        ("range_upper_inc", |s, c| one(s, c, |r| Some(r.upper.inclusive.into()))),
        ("range_lower_inf", |s, c| {
            one(s, c, |r| Some((!r.empty && r.lower.value.is_none()).into()))
        }),
        ("range_upper_inf", |s, c| {
            one(s, c, |r| Some((!r.empty && r.upper.value.is_none()).into()))
        }),
        ("range_contains_elem", |s, c| contains_value(s, c, 0, 1)),
        ("elem_contained_by_range", |s, c| contains_value(s, c, 1, 0)),
        ("range_eq", |s, c| test(s, c, ops::equal)),
        ("range_ne", |s, c| test(s, c, |s, t, a, b| Ok(!ops::equal(s, t, a, b)?))),
        ("range_contains", |s, c| test(s, c, ops::contains)),
        ("range_contained_by", |s, c| test(s, c, |s, t, a, b| ops::contains(s, t, b, a))),
        ("range_before", |s, c| test(s, c, ops::is_before)),
        ("range_after", |s, c| test(s, c, ops::is_after)),
        ("range_adjacent", |s, c| test(s, c, ops::adjacent)),
        ("range_overlaps", |s, c| test(s, c, ops::overlaps)),
        ("range_overleft", |s, c| test(s, c, ops::ends_within)),
        ("range_overright", |s, c| test(s, c, ops::starts_within)),
        ("range_minus", |s, c| joined(s, c, ops::minus)),
        ("range_union", |s, c| joined(s, c, |s, t, a, b| ops::union(s, t, a, b, true))),
        ("range_merge", |s, c| joined(s, c, |s, t, a, b| ops::union(s, t, a, b, false))),
        ("range_intersect", |s, c| joined(s, c, ops::intersect)),
        ("range_minus_multi", minus_multi),
        ("range_intersect_agg_transfn", intersect_agg),
        ("range_cmp", |s, c| ordered(s, c, |o| (o as i32).into())),
        ("range_lt", |s, c| ordered(s, c, |o| o.is_lt().into())),
        ("range_le", |s, c| ordered(s, c, |o| o.is_le().into())),
        ("range_ge", |s, c| ordered(s, c, |o| o.is_ge().into())),
        ("range_gt", |s, c| ordered(s, c, |o| o.is_gt().into())),
        ("hash_range", hash_range),
        ("hash_range_extended", hash_range_extended),
    ]);
}

fn constructor2(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    construct(s, call, true, false)
}

fn constructor3(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let Some(flags) = call.arg_opt(2) else {
        return Err(SqlError::new(
            states::DATA_EXCEPTION,
            "range constructor flags argument must not be null",
        ));
    };
    let (lower, upper) = match flags.as_bytes()? {
        b"[]" => (true, true),
        b"[)" => (true, false),
        b"(]" => (false, true),
        b"()" => (false, false),
        _ => {
            return Err(SqlError::new(states::SYNTAX_ERROR, "invalid range bound flags")
                .hint("Valid values are \"[]\", \"[)\", \"(]\", and \"()\"."));
        }
    };
    construct(s, call, lower, upper)
}

fn construct(
    s: &mut Session,
    call: &mut FnCall<'_>,
    lower: bool,
    upper: bool,
) -> SqlResult<Option<Datum>> {
    let info = range_info(s, call.info.result_type)?;
    let lower = Bound { value: call.arg_opt(0).cloned(), inclusive: lower, lower: true };
    let upper = Bound { value: call.arg_opt(1).cloned(), inclusive: upper, lower: false };
    info.make(s, lower, upper)?.to_datum(&info).map(Some)
}

fn one(
    s: &mut Session,
    call: &mut FnCall<'_>,
    get: impl Fn(Range) -> Option<Datum>,
) -> SqlResult<Option<Datum>> {
    Ok(get(take_apart(s, call.arg(0)?)?.1))
}

fn contains_value(
    s: &mut Session,
    call: &mut FnCall<'_>,
    range: usize,
    value: usize,
) -> SqlResult<Option<Datum>> {
    let (info, range) = take_apart(s, call.arg(range)?)?;
    Ok(Some(ops::contains_value(s, &info, &range, call.arg(value)?)?.into()))
}

fn pair(s: &mut Session, call: &FnCall<'_>) -> SqlResult<(Rc<RangeInfo>, Range, Range)> {
    let (info, a) = take_apart(s, call.arg(0)?)?;
    let b = call.arg(1)?;
    if type_of(b)? != a.type_oid {
        return Err(SqlError::internal("range types do not match"));
    }
    let b = Range::from_datum(b, &info)?;
    Ok((info, a, b))
}

fn test(
    s: &mut Session,
    call: &mut FnCall<'_>,
    operator: impl Fn(&mut Session, &RangeInfo, &Range, &Range) -> SqlResult<bool>,
) -> SqlResult<Option<Datum>> {
    let (info, a, b) = pair(s, call)?;
    Ok(Some(operator(s, &info, &a, &b)?.into()))
}

fn joined(
    s: &mut Session,
    call: &mut FnCall<'_>,
    operator: impl Fn(&mut Session, &RangeInfo, &Range, &Range) -> SqlResult<Range>,
) -> SqlResult<Option<Datum>> {
    let (info, a, b) = pair(s, call)?;
    operator(s, &info, &a, &b)?.to_datum(&info).map(Some)
}

fn ordered(
    s: &mut Session,
    call: &mut FnCall<'_>,
    result: impl Fn(Ordering) -> Datum,
) -> SqlResult<Option<Datum>> {
    s.check_stack()?;
    let (info, a, b) = pair(s, call)?;
    Ok(Some(result(ops::compare(s, &info, &a, &b)?)))
}

fn minus_multi(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    next_of(call, |call| {
        let (info, a, b) = pair(s, call)?;
        let parts = ops::minus_all(s, &info, &a, &b)?;
        Ok(parts.into_iter().map(move |r| r.to_datum(&info).map(Some)))
    })
}

fn intersect_agg(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    if call.state.agg.is_none() {
        return Err(SqlError::internal(
            "range_intersect_agg_transfn called in non-aggregate context",
        ));
    }
    let oid = arg_type(call, 1)?;
    if s.type_info(oid)?.kind != pg_type::TYPTYPE_RANGE {
        return Err(SqlError::internal("range_intersect_agg must be called with a range"));
    }
    joined(s, call, ops::intersect)
}

/// The hash of a value of the bounds: `f(value)` or `f(value, seed)`.
pub(crate) fn bound_hash(s: &mut Session, info: &RangeInfo, extended: bool) -> SqlResult<Oid> {
    let ops = type_ops(s, info.subtype)?;
    let found = if extended { ops.hash_extended } else { ops.hash };
    if found.is_valid() {
        return Ok(found);
    }
    let name = format_type(s, info.subtype)?;
    Err(SqlError::new(
        states::UNDEFINED_FUNCTION,
        format!("could not identify a hash function for type {name}"),
    ))
}

fn give(s: &mut Session, hash: Oid, collation: Oid, args: &[Option<Datum>]) -> SqlResult<Datum> {
    s.call(hash, collation, args)?.ok_or_else(|| SqlError::internal("a hash function gave a null"))
}

/// The hash of a range, with the function of its bounds.
pub(crate) fn hash(s: &mut Session, info: &RangeInfo, hash: Oid, range: &Range) -> SqlResult<u32> {
    let mut bound = |b: &Bound| match &b.value {
        Some(value) if !range.empty => {
            Ok(give(s, hash, info.collation, &[Some(value.clone())])?.as_i32()? as u32)
        }
        _ => Ok::<u32, SqlError>(0),
    };
    let (lower, upper) = (bound(&range.lower)?, bound(&range.upper)?);
    let flags = Some(i32::from(range.flags()).into());
    let flags = give(s, f::F_HASHINT4, Oid::INVALID, &[flags])?.as_i32()? as u32;
    Ok((flags ^ lower).rotate_left(1) ^ upper)
}

/// The 64-bit hash of a range with a seed.
pub(crate) fn hash_extended(
    s: &mut Session,
    info: &RangeInfo,
    hash: Oid,
    range: &Range,
    seed: &Datum,
) -> SqlResult<u64> {
    let mut bound = |b: &Bound| match &b.value {
        Some(value) if !range.empty => {
            let args = [Some(value.clone()), Some(seed.clone())];
            Ok(give(s, hash, info.collation, &args)?.as_i64()? as u64)
        }
        _ => Ok::<u64, SqlError>(0),
    };
    let (lower, upper) = (bound(&range.lower)?, bound(&range.upper)?);
    let args = [Some(i32::from(range.flags()).into()), Some(seed.clone())];
    let flags = give(s, f::F_HASHINT4EXTENDED, Oid::INVALID, &args)?.as_i64()? as u64;
    Ok(rotate_halves(flags ^ lower) ^ upper)
}

/// Rotates each half of a number one bit to the left.
fn rotate_halves(v: u64) -> u64 {
    ((v << 1) & 0xffff_fffe_ffff_fffe) | ((v >> 31) & 0x0000_0001_0000_0001)
}

fn hash_range(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    s.check_stack()?;
    let (info, range) = take_apart(s, call.arg(0)?)?;
    let function = bound_hash(s, &info, false)?;
    Ok(Some((hash(s, &info, function, &range)? as i32).into()))
}

fn hash_range_extended(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    s.check_stack()?;
    let (info, range) = take_apart(s, call.arg(0)?)?;
    let function = bound_hash(s, &info, true)?;
    Ok(Some((hash_extended(s, &info, function, &range, call.arg(1)?)? as i64).into()))
}
