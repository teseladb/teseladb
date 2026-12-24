//! The operators of multiranges, over multiranges taken apart. A range next to a multirange is one of a single range.

use std::cmp::Ordering;

use teseladb_rel_core::{Datum, Session, SqlResult};

use crate::range::{Range, RangeInfo, ops as one};

/// The range `compare` finds: it says whether the one looked for is before, there or after.
fn find(
    ranges: &[Range],
    mut compare: impl FnMut(&Range) -> SqlResult<Ordering>,
) -> SqlResult<Option<&Range>> {
    let (mut from, mut to) = (0, ranges.len());
    while from < to {
        let middle = (from + to) / 2;
        match compare(&ranges[middle])? {
            Ordering::Less => to = middle,
            Ordering::Greater => from = middle + 1,
            Ordering::Equal => return Ok(Some(&ranges[middle])),
        }
    }
    Ok(None)
}

/// Whether some range has a value.
pub fn contains_value(
    s: &mut Session,
    t: &RangeInfo,
    ranges: &[Range],
    value: &Datum,
) -> SqlResult<bool> {
    Ok(find(ranges, |r| one::place(s, t, r, value))?.is_some())
}

/// The first range found of those that share a bound or a value with one that is not empty.
fn touching<'a>(
    s: &mut Session,
    t: &RangeInfo,
    ranges: &'a [Range],
    range: &Range,
) -> SqlResult<Option<&'a Range>> {
    find(ranges, |r| {
        if t.compare_bounds(s, &range.upper, &r.lower)?.is_lt() {
            return Ok(Ordering::Less);
        }
        Ok(if t.compare_bounds(s, &range.lower, &r.upper)?.is_gt() {
            Ordering::Greater
        } else {
            Ordering::Equal
        })
    })
}

/// Whether a multirange has every value of a range.
pub fn contains_range(
    s: &mut Session,
    t: &RangeInfo,
    ranges: &[Range],
    range: &Range,
) -> SqlResult<bool> {
    if range.empty {
        return Ok(true);
    }
    match touching(s, t, ranges, range)? {
        Some(found) => one::contains(s, t, found, range),
        None => Ok(false),
    }
}

/// Whether a range has every value of a multirange.
pub fn range_contains(
    s: &mut Session,
    t: &RangeInfo,
    range: &Range,
    ranges: &[Range],
) -> SqlResult<bool> {
    let ([first, ..], [.., last]) = (ranges, ranges) else { return Ok(true) };
    Ok(!range.empty
        && t.compare_bounds(s, &range.lower, &first.lower)?.is_le()
        && t.compare_bounds(s, &range.upper, &last.upper)?.is_ge())
}

/// Whether a range shares a value with a multirange.
pub fn overlaps_range(
    s: &mut Session,
    t: &RangeInfo,
    ranges: &[Range],
    range: &Range,
) -> SqlResult<bool> {
    Ok(!range.empty && touching(s, t, ranges, range)?.is_some())
}

/// Whether two multiranges share a value.
pub fn overlaps(s: &mut Session, t: &RangeInfo, a: &[Range], b: &[Range]) -> SqlResult<bool> {
    let mut a = a.iter().peekable();
    for range in b {
        let Some(found) = reaching(s, t, &mut a, range)? else { return Ok(false) };
        if one::overlaps(s, t, found, range)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether the first multirange has every value of the second.
pub fn contains(s: &mut Session, t: &RangeInfo, a: &[Range], b: &[Range]) -> SqlResult<bool> {
    let mut a = a.iter().peekable();
    for range in b {
        let Some(found) = reaching(s, t, &mut a, range)? else { return Ok(false) };
        if !one::contains(s, t, found, range)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Goes on to the first range that does not end before another starts.
fn reaching<'a>(
    s: &mut Session,
    t: &RangeInfo,
    ranges: &mut std::iter::Peekable<std::slice::Iter<'a, Range>>,
    range: &Range,
) -> SqlResult<Option<&'a Range>> {
    while let Some(next) = ranges.peek().copied() {
        if !one::is_before(s, t, next, range)? {
            return Ok(Some(next));
        }
        ranges.next();
    }
    Ok(None)
}

/// Whether two multiranges have the same values.
pub fn equal(s: &mut Session, t: &RangeInfo, a: &[Range], b: &[Range]) -> SqlResult<bool> {
    Ok(a.len() == b.len() && compare(s, t, a, b)?.is_eq())
}

/// The order of two multiranges, range by range.
pub fn compare(s: &mut Session, t: &RangeInfo, a: &[Range], b: &[Range]) -> SqlResult<Ordering> {
    for (x, y) in a.iter().zip(b) {
        let order = one::compare(s, t, x, y)?;
        if order.is_ne() {
            return Ok(order);
        }
    }
    Ok(a.len().cmp(&b.len()))
}

/// Whether the first one ends before the second starts.
pub fn is_before(s: &mut Session, t: &RangeInfo, a: &[Range], b: &[Range]) -> SqlResult<bool> {
    match (a, b) {
        ([.., last], [first, ..]) => one::is_before(s, t, last, first),
        _ => Ok(false),
    }
}

/// Whether the first one does not go beyond the end of the second.
pub fn ends_within(s: &mut Session, t: &RangeInfo, a: &[Range], b: &[Range]) -> SqlResult<bool> {
    match (a, b) {
        ([.., a], [.., b]) => one::ends_within(s, t, a, b),
        _ => Ok(false),
    }
}

/// Whether the first one does not start before the second.
pub fn starts_within(s: &mut Session, t: &RangeInfo, a: &[Range], b: &[Range]) -> SqlResult<bool> {
    match (a, b) {
        ([a, ..], [b, ..]) => one::starts_within(s, t, a, b),
        _ => Ok(false),
    }
}

/// Whether one of them ends where the other starts.
pub fn adjacent(s: &mut Session, t: &RangeInfo, a: &[Range], b: &[Range]) -> SqlResult<bool> {
    let ([first_a, ..], [.., last_a]) = (a, a) else { return Ok(false) };
    let ([first_b, ..], [.., last_b]) = (b, b) else { return Ok(false) };
    if first_b.empty {
        return Ok(false);
    }
    Ok(one::bounds_adjacent(s, t, &last_a.upper, &first_b.lower)?
        || one::bounds_adjacent(s, t, &last_b.upper, &first_a.lower)?)
}

/// The values of the first multirange that the second has not.
pub fn minus(s: &mut Session, t: &RangeInfo, a: &[Range], b: &[Range]) -> SqlResult<Vec<Range>> {
    let mut out = Vec::new();
    let mut b = b.iter().peekable();
    for range in a {
        let mut left = range.clone();
        while let Some(next) = b.peek().copied() {
            if !one::is_before(s, t, next, &left)? {
                break;
            }
            b.next();
        }
        while let Some(next) = b.peek().copied() {
            if let Some((first, rest)) = one::split(s, t, &left, next)? {
                out.push(first);
                left = rest;
                b.next();
            } else if one::overlaps(s, t, &left, next)? {
                left = one::minus(s, t, &left, next)?;
                if left.empty || one::is_before(s, t, &left, next)? {
                    break;
                }
                b.next();
            } else {
                break;
            }
        }
        out.push(left);
    }
    Ok(out)
}

/// The values two multiranges share.
pub fn intersect(
    s: &mut Session,
    t: &RangeInfo,
    a: &[Range],
    b: &[Range],
) -> SqlResult<Vec<Range>> {
    let mut out = Vec::new();
    let mut b = b.iter().peekable();
    for range in a {
        while let Some(next) = b.peek().copied() {
            if !one::is_before(s, t, next, range)? {
                break;
            }
            b.next();
        }
        while let Some(next) = b.peek().copied() {
            if !one::overlaps(s, t, range, next)? {
                break;
            }
            out.push(one::intersect(s, t, range, next)?);
            if !one::ends_within(s, t, next, range)? {
                break;
            }
            b.next();
        }
    }
    Ok(out)
}
