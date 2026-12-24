//! The class of ranges and multiranges for GiST. Translated from utils/adt/rangetypes_gist.c of the reference (see NOTICE).
//!
//! The key of a page is the range that has those of its entries, with a mark when one of them is empty: the bounds do not
//! show it. The key of a multirange is the range from its start to its end, and its rows are looked at again.

use teseladb_rel_core::ids::pg_type::{ANYMULTIRANGEOID, ANYRANGEOID};
use teseladb_rel_core::index_support::{
    GistConsistent, GistEntry, GistPenalty, GistSame, GistUnion, PLACEHOLDER, context,
};
use teseladb_rel_core::{Datum, FnCall, FnTable, Oid, Session, SqlError, SqlResult};

use super::range_split;
use crate::multirange::{self, ops as many};
use crate::range::{self, Range, RangeInfo, ops as one};

/// The numbers of the operators in the classes of ranges.
pub(super) mod strategy {
    pub const BEFORE: i16 = 1;
    pub const OVERLEFT: i16 = 2;
    pub const OVERLAPS: i16 = 3;
    pub const OVERRIGHT: i16 = 4;
    pub const AFTER: i16 = 5;
    pub const ADJACENT: i16 = 6;
    pub const CONTAINS: i16 = 7;
    pub const CONTAINED_BY: i16 = 8;
    pub const CONTAINS_ELEMENT: i16 = 16;
    pub const EQUAL: i16 = 18;
}

const INFINITE_BOUND: f32 = 2.0;
const CONTAINS_EMPTY: f32 = 1.0;
/// How far two bounds are when the type has no function that says it.
const DEFAULT_DISTANCE: f64 = 1.0;

pub(super) fn unknown(strategy: i16) -> SqlError {
    SqlError::internal(format!("unrecognized range strategy: {strategy}"))
}

/// How far a value is from a lower one, or `None` when the type has no function that says it.
pub(super) fn distance(
    s: &mut Session,
    t: &RangeInfo,
    high: &Datum,
    low: &Datum,
) -> SqlResult<Option<f64>> {
    if !t.subdiff.is_valid() {
        return Ok(None);
    }
    let found = s.call(t.subdiff, t.collation, &[Some(high.clone()), Some(low.clone())])?;
    let found =
        found.ok_or_else(|| SqlError::internal(format!("function {} returned NULL", t.subdiff)))?;
    let found = found.as_f64()?;
    // A function that is wrong gives something below zero.
    Ok(Some(if found >= 0.0 { found } else { 0.0 }))
}

/// The smallest range that has two others.
pub(super) fn cover(s: &mut Session, t: &RangeInfo, a: &Range, b: &Range) -> SqlResult<Range> {
    let has_empty = a.empty || b.empty || a.contains_empty || b.contains_empty;
    if a.empty || b.empty {
        let other = if a.empty { b } else { a };
        return Ok(Range { contains_empty: !other.empty, ..other.clone() });
    }
    let first = t.compare_bounds(s, &a.lower, &b.lower)?.is_le();
    let last = t.compare_bounds(s, &a.upper, &b.upper)?.is_ge();
    let made = match (first, last) {
        (true, true) => a.clone(),
        (false, false) => b.clone(),
        _ => {
            let lower = if first { &a.lower } else { &b.lower };
            let upper = if last { &a.upper } else { &b.upper };
            t.make(s, lower.clone(), upper.clone())?
        }
    };
    Ok(Range { contains_empty: has_empty, ..made })
}

/// Whether some row below a key can meet a condition with a range or a multirange. A range is a list of one, or of none
/// when it is empty.
fn may_have(
    s: &mut Session,
    t: &RangeInfo,
    strategy: i16,
    key: &Range,
    query: &[Range],
) -> SqlResult<bool> {
    let keys = std::slice::from_ref(key);
    let nothing = key.empty || query.is_empty();
    let has_empty = key.empty || key.contains_empty;
    match strategy {
        strategy::BEFORE..=strategy::AFTER | strategy::ADJACENT if nothing => Ok(false),
        strategy::BEFORE => Ok(!many::starts_within(s, t, keys, query)?),
        strategy::OVERLEFT => Ok(!many::is_before(s, t, query, keys)?),
        strategy::OVERLAPS => many::overlaps_range(s, t, query, key),
        strategy::OVERRIGHT => Ok(!many::is_before(s, t, keys, query)?),
        strategy::AFTER => Ok(!many::ends_within(s, t, keys, query)?),
        strategy::ADJACENT => {
            Ok(many::adjacent(s, t, query, keys)? || many::overlaps_range(s, t, query, key)?)
        }
        strategy::CONTAINS => many::range_contains(s, t, key, query),
        strategy::CONTAINED_BY => Ok(has_empty || many::overlaps_range(s, t, query, key)?),
        strategy::EQUAL if query.is_empty() => Ok(has_empty),
        strategy::EQUAL => many::range_contains(s, t, key, query),
        _ => Err(unknown(strategy)),
    }
}

/// Whether the key of a row meets a condition with a range or a multirange.
fn meets(
    s: &mut Session,
    t: &RangeInfo,
    strategy: i16,
    key: &Range,
    query: &[Range],
) -> SqlResult<bool> {
    let keys = std::slice::from_ref(key);
    match strategy {
        strategy::BEFORE => many::is_before(s, t, keys, query),
        strategy::OVERLEFT => many::ends_within(s, t, keys, query),
        strategy::OVERLAPS => many::overlaps_range(s, t, query, key),
        strategy::OVERRIGHT => many::starts_within(s, t, keys, query),
        strategy::AFTER => many::is_before(s, t, query, keys),
        strategy::ADJACENT => many::adjacent(s, t, query, keys),
        strategy::CONTAINS => many::range_contains(s, t, key, query),
        strategy::CONTAINED_BY => many::contains_range(s, t, query, key),
        strategy::EQUAL => {
            let ([first, ..], [.., last]) = (query, query) else { return Ok(key.empty) };
            Ok(!key.empty
                && t.compare_bounds(s, &key.lower, &first.lower)?.is_eq()
                && t.compare_bounds(s, &key.upper, &last.upper)?.is_eq())
        }
        _ => Err(unknown(strategy)),
    }
}

/// Answers a condition; `own` is the type of the query when the operator does not say it.
fn answer(
    s: &mut Session,
    call: &mut FnCall<'_>,
    own: Oid,
    recheck: bool,
) -> SqlResult<Option<Datum>> {
    let support = context::<GistConsistent>(call)?;
    let mut data = support.set();
    data.recheck = recheck;
    let (t, key) = range::take_apart(s, &data.key)?;
    let (query, strategy) = (call.arg(1)?, call.arg_i16(2)?);
    let subtype = call.arg(3)?.as_oid()?;
    let query = match if subtype.is_valid() { subtype } else { own } {
        ANYRANGEOID => {
            let range = range::take_apart(s, query)?.1;
            if range.empty { Vec::new() } else { vec![range] }
        }
        ANYMULTIRANGEOID => multirange::take_apart(s, query)?.1.ranges,
        _ if strategy == strategy::CONTAINS_ELEMENT => {
            return Ok(Some(one::contains_value(s, &t, &key, query)?.into()));
        }
        _ => return Err(unknown(strategy)),
    };
    let found = if data.leaf {
        meets(s, &t, strategy, &key, &query)?
    } else {
        may_have(s, &t, strategy, &key, &query)?
    };
    Ok(Some(found.into()))
}

fn consistent(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    answer(s, call, ANYRANGEOID, false)
}

fn multirange_consistent(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    answer(s, call, ANYMULTIRANGEOID, true)
}

fn multirange_compress(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let support = context::<GistEntry>(call)?;
    let mut entry = support.set();
    if entry.leaf {
        let (t, value) = multirange::take_apart(s, &entry.key)?;
        entry.key = value.span(s, &t)?.to_datum(&t)?;
    }
    Ok(Some(PLACEHOLDER))
}

fn union(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let support = context::<GistUnion>(call)?;
    let data = support.get();
    let [first, rest @ ..] = data.entries.as_slice() else {
        return Err(SqlError::internal("a union of no ranges"));
    };
    let (t, mut all) = range::take_apart(s, first)?;
    for value in rest {
        all = cover(s, &t, &all, &Range::from_datum(value, &t)?)?;
    }
    Ok(Some(all.to_datum(&t)?))
}

fn same(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let (t, a) = range::take_apart(s, call.arg(0)?)?;
    let b = range::take_apart(s, call.arg(1)?)?.1;
    // The mark of the empty ranges is not in the operator.
    let same = a.flags() == b.flags() && one::equal(s, &t, &a, &b)?;
    context::<GistSame>(call)?.set().same = same;
    Ok(Some(PLACEHOLDER))
}

/// How much a range grows, at its start and at its end, to have another whose bounds of `sides` have values, as its own.
fn growth(
    s: &mut Session,
    t: &RangeInfo,
    original: &Range,
    new: &Range,
    sides: [bool; 2],
) -> SqlResult<f32> {
    let mut total = 0.0;
    if sides[0] && t.compare_bounds(s, &new.lower, &original.lower)?.is_lt() {
        total += between(s, t, &original.lower.value, &new.lower.value)?;
    }
    if sides[1] && t.compare_bounds(s, &new.upper, &original.upper)?.is_gt() {
        total += between(s, t, &new.upper.value, &original.upper.value)?;
    }
    Ok(total as f32)
}

fn between(
    s: &mut Session,
    t: &RangeInfo,
    high: &Option<Datum>,
    low: &Option<Datum>,
) -> SqlResult<f64> {
    let (Some(high), Some(low)) = (high, low) else { return Ok(DEFAULT_DISTANCE) };
    Ok(distance(s, t, high, low)?.unwrap_or(DEFAULT_DISTANCE))
}

/// What it costs to add a range to those below a key. The order of what matters: ordinary ranges stay apart from the
/// rest, a key does not change its class, and it grows little.
fn cost(s: &mut Session, t: &RangeInfo, original: &Range, new: &Range) -> SqlResult<f32> {
    let open =
        |r: &Range| [!r.empty && r.lower.value.is_none(), !r.empty && r.upper.value.is_none()];
    let (ends, has_empty) = (open(original), original.empty || original.contains_empty);
    if new.empty {
        return Ok(match ends {
            _ if original.empty => 0.0,
            _ if has_empty => CONTAINS_EMPTY,
            [true, true] => 2.0 * CONTAINS_EMPTY,
            [false, false] => 4.0 * CONTAINS_EMPTY,
            _ => 3.0 * CONTAINS_EMPTY,
        });
    }
    match open(new) {
        [true, true] => {
            let cost = match ends {
                [true, true] => 0.0,
                [false, false] => 2.0 * INFINITE_BOUND,
                _ => INFINITE_BOUND,
            };
            Ok(cost + if has_empty { CONTAINS_EMPTY } else { 0.0 })
        }
        [false, false] => {
            if original.empty || ends != [false, false] {
                return Ok(f32::INFINITY);
            }
            growth(s, t, original, new, [true, true])
        }
        // It has no end on one side: the key has to have none there either.
        [lower, upper] => {
            if !(lower && ends[0] || upper && ends[1]) {
                return Ok(f32::INFINITY);
            }
            if ends == [true, true] {
                return Ok(0.0);
            }
            growth(s, t, original, new, [upper, lower])
        }
    }
}

fn penalty(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let support = context::<GistPenalty>(call)?;
    let mut data = support.set();
    let (t, original) = range::take_apart(s, &data.original)?;
    let new = range::take_apart(s, &data.new)?.1;
    if original.type_oid != new.type_oid {
        return Err(SqlError::internal("range types do not match"));
    }
    data.penalty = cost(s, &t, &original, &new)?;
    Ok(Some(PLACEHOLDER))
}

/// Adds the functions of the class.
pub(super) fn register(table: &mut FnTable) {
    table.add(&[
        ("range_gist_consistent", consistent),
        ("multirange_gist_consistent", multirange_consistent),
        ("multirange_gist_compress", multirange_compress),
        ("range_gist_union", union),
        ("range_gist_same", same),
        ("range_gist_penalty", penalty),
        ("range_gist_picksplit", range_split::pick_split),
    ]);
}
