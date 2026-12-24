//! The operators of ranges, over ranges taken apart.

use std::cmp::Ordering;

use teseladb_rel_core::{Datum, Session, SqlError, SqlResult, states};

use super::{Bound, Range, RangeInfo};

/// Whether two ranges have the same values.
pub fn equal(s: &mut Session, t: &RangeInfo, a: &Range, b: &Range) -> SqlResult<bool> {
    if a.empty || b.empty {
        return Ok(a.empty == b.empty);
    }
    Ok(t.compare_bounds(s, &a.lower, &b.lower)?.is_eq()
        && t.compare_bounds(s, &a.upper, &b.upper)?.is_eq())
}

/// The order of two ranges: the empty one first, then by the lower bound and by the upper one.
pub fn compare(s: &mut Session, t: &RangeInfo, a: &Range, b: &Range) -> SqlResult<Ordering> {
    if a.empty || b.empty {
        return Ok(b.empty.cmp(&a.empty));
    }
    let order = t.compare_bounds(s, &a.lower, &b.lower)?;
    if order.is_ne() { Ok(order) } else { t.compare_bounds(s, &a.upper, &b.upper) }
}

/// Whether a range has a value.
pub fn contains_value(
    s: &mut Session,
    t: &RangeInfo,
    range: &Range,
    value: &Datum,
) -> SqlResult<bool> {
    if range.empty {
        return Ok(false);
    }
    Ok(place(s, t, range, value)?.is_eq())
}

/// Where a value is: before a range that is not empty, inside or after.
pub fn place(s: &mut Session, t: &RangeInfo, range: &Range, value: &Datum) -> SqlResult<Ordering> {
    if let Some(lower) = &range.lower.value {
        let order = t.compare_values(s, lower, value)?;
        if order.is_gt() || order.is_eq() && !range.lower.inclusive {
            return Ok(Ordering::Less);
        }
    }
    if let Some(upper) = &range.upper.value {
        let order = t.compare_values(s, upper, value)?;
        if order.is_lt() || order.is_eq() && !range.upper.inclusive {
            return Ok(Ordering::Greater);
        }
    }
    Ok(Ordering::Equal)
}

/// Whether the first range has every value of the second.
pub fn contains(s: &mut Session, t: &RangeInfo, a: &Range, b: &Range) -> SqlResult<bool> {
    if b.empty || a.empty {
        return Ok(b.empty);
    }
    Ok(t.compare_bounds(s, &a.lower, &b.lower)?.is_le()
        && t.compare_bounds(s, &a.upper, &b.upper)?.is_ge())
}

/// Whether the first one ends before the second starts.
pub fn is_before(s: &mut Session, t: &RangeInfo, a: &Range, b: &Range) -> SqlResult<bool> {
    Ok(!a.empty && !b.empty && t.compare_bounds(s, &a.upper, &b.lower)?.is_lt())
}

/// Whether the first one starts after the second ends.
pub fn is_after(s: &mut Session, t: &RangeInfo, a: &Range, b: &Range) -> SqlResult<bool> {
    Ok(!a.empty && !b.empty && t.compare_bounds(s, &a.lower, &b.upper)?.is_gt())
}

/// Whether two ranges share a value.
pub fn overlaps(s: &mut Session, t: &RangeInfo, a: &Range, b: &Range) -> SqlResult<bool> {
    if a.empty || b.empty {
        return Ok(false);
    }
    let inside = |s: &mut Session, x: &Bound, of: &Range| -> SqlResult<bool> {
        Ok(t.compare_bounds(s, x, &of.lower)?.is_ge() && t.compare_bounds(s, x, &of.upper)?.is_le())
    };
    Ok(inside(s, &a.lower, b)? || inside(s, &b.lower, a)?)
}

/// Whether the first one does not go beyond the end of the second.
pub fn ends_within(s: &mut Session, t: &RangeInfo, a: &Range, b: &Range) -> SqlResult<bool> {
    Ok(!a.empty && !b.empty && t.compare_bounds(s, &a.upper, &b.upper)?.is_le())
}

/// Whether the first one does not start before the second.
pub fn starts_within(s: &mut Session, t: &RangeInfo, a: &Range, b: &Range) -> SqlResult<bool> {
    Ok(!a.empty && !b.empty && t.compare_bounds(s, &a.lower, &b.lower)?.is_ge())
}

/// Whether nothing fits between an upper bound and a lower one that do not overlap.
pub fn bounds_adjacent(
    s: &mut Session,
    t: &RangeInfo,
    upper: &Bound,
    lower: &Bound,
) -> SqlResult<bool> {
    Ok(match t.compare_bound_values(s, upper, lower)? {
        Ordering::Less => {
            // Without a canonical form nobody knows whether there are values between the two.
            t.canonical.is_valid() && t.make(s, upper.flipped(), lower.flipped())?.empty
        }
        Ordering::Equal => upper.inclusive != lower.inclusive,
        Ordering::Greater => false,
    })
}

/// Whether two ranges touch without sharing a value.
pub fn adjacent(s: &mut Session, t: &RangeInfo, a: &Range, b: &Range) -> SqlResult<bool> {
    Ok(!a.empty
        && !b.empty
        && (bounds_adjacent(s, t, &a.upper, &b.lower)?
            || bounds_adjacent(s, t, &b.upper, &a.lower)?))
}

/// The orders of the bounds of two ranges, crossed.
struct Orders {
    lower_lower: Ordering,
    lower_upper: Ordering,
    upper_lower: Ordering,
    upper_upper: Ordering,
}

fn orders(s: &mut Session, t: &RangeInfo, a: &Range, b: &Range) -> SqlResult<Orders> {
    Ok(Orders {
        lower_lower: t.compare_bounds(s, &a.lower, &b.lower)?,
        lower_upper: t.compare_bounds(s, &a.lower, &b.upper)?,
        upper_lower: t.compare_bounds(s, &a.upper, &b.lower)?,
        upper_upper: t.compare_bounds(s, &a.upper, &b.upper)?,
    })
}

/// The values of the first range that the second has not, as one range.
pub fn minus(s: &mut Session, t: &RangeInfo, a: &Range, b: &Range) -> SqlResult<Range> {
    if a.empty || b.empty {
        return Ok(a.clone());
    }
    let o = orders(s, t, a, b)?;
    if o.lower_lower.is_lt() && o.upper_upper.is_gt() {
        return Err(SqlError::new(
            states::DATA_EXCEPTION,
            "result of range difference would not be contiguous",
        ));
    }
    Ok(minus_all(s, t, a, b)?.pop().unwrap_or_else(|| Range::empty(t.type_oid)))
}

/// The values of the first range that the second has not, as up to two ranges.
pub fn minus_all(s: &mut Session, t: &RangeInfo, a: &Range, b: &Range) -> SqlResult<Vec<Range>> {
    if a.empty {
        return Ok(vec![]);
    }
    if b.empty {
        return Ok(vec![a.clone()]);
    }
    let o = orders(s, t, a, b)?;
    if o.lower_lower.is_lt() && o.upper_upper.is_gt() {
        let first = t.make(s, a.lower.clone(), b.lower.flipped())?;
        return Ok(vec![first, t.make(s, b.upper.flipped(), a.upper.clone())?]);
    }
    if o.lower_upper.is_gt() || o.upper_lower.is_lt() {
        return Ok(vec![a.clone()]);
    }
    if o.lower_lower.is_ge() && o.upper_upper.is_le() {
        return Ok(vec![]);
    }
    if o.lower_lower.is_le() && o.upper_lower.is_ge() && o.upper_upper.is_le() {
        return Ok(vec![t.make(s, a.lower.clone(), b.lower.flipped())?]);
    }
    Ok(vec![t.make(s, b.upper.flipped(), a.upper.clone())?])
}

/// The range from the first start to the last end of two. With `strict` they must overlap or touch.
pub fn union(
    s: &mut Session,
    t: &RangeInfo,
    a: &Range,
    b: &Range,
    strict: bool,
) -> SqlResult<Range> {
    if a.empty {
        return Ok(b.clone());
    }
    if b.empty {
        return Ok(a.clone());
    }
    if strict && !overlaps(s, t, a, b)? && !adjacent(s, t, a, b)? {
        return Err(SqlError::new(
            states::DATA_EXCEPTION,
            "result of range union would not be contiguous",
        ));
    }
    let first = t.compare_bounds(s, &a.lower, &b.lower)?.is_lt();
    let last = t.compare_bounds(s, &a.upper, &b.upper)?.is_gt();
    let lower = if first { &a.lower } else { &b.lower };
    let upper = if last { &a.upper } else { &b.upper };
    Ok(t.make(s, lower.clone(), upper.clone())?)
}

/// The values two ranges share.
pub fn intersect(s: &mut Session, t: &RangeInfo, a: &Range, b: &Range) -> SqlResult<Range> {
    if !overlaps(s, t, a, b)? {
        return Ok(Range::empty(t.type_oid));
    }
    let last = t.compare_bounds(s, &a.lower, &b.lower)?.is_ge();
    let first = t.compare_bounds(s, &a.upper, &b.upper)?.is_le();
    let lower = if last { &a.lower } else { &b.lower };
    let upper = if first { &a.upper } else { &b.upper };
    Ok(t.make(s, lower.clone(), upper.clone())?)
}

/// The two parts of a range around one strictly inside it, or `None`.
pub fn split(
    s: &mut Session,
    t: &RangeInfo,
    a: &Range,
    b: &Range,
) -> SqlResult<Option<(Range, Range)>> {
    if t.compare_bounds(s, &a.lower, &b.lower)?.is_lt()
        && t.compare_bounds(s, &a.upper, &b.upper)?.is_gt()
    {
        let first = t.make(s, a.lower.clone(), b.lower.flipped())?;
        return Ok(Some((first, t.make(s, b.upper.flipped(), a.upper.clone())?)));
    }
    Ok(None)
}
