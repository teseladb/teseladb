//! The class of operators for GiST whose keys are the elements themselves, in order, those of all the rows of a page
//! together. A key with too many is kept as ranges.

use std::rc::Rc;

use teseladb_rel_core::index_support::{
    GistConsistent, GistEntry, GistPenalty, GistSame, GistSplit, GistUnion, OpclassOptions,
    PLACEHOLDER, Support, context,
};
use teseladb_rel_core::{Datum, FnCall, Session, SqlError, SqlResult, states};

use super::query::Query;
use super::{Strategy, ints};
use crate::signature::Splitter;
use crate::support::{IntOption, int_option};

/// The ranges that a key has at most.
const RANGES: IntOption = IntOption { name: "numranges", default: 100, min: 1, max: 252 };

/// The most elements that the ranges of a key can stand for.
const MAX_ELEMENTS: i64 = 0x3fff_ffff / 8 / 2;

pub(super) fn options(_: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let support = context::<OpclassOptions>(c)?;
    let mut options = support.set();
    options.made = Some(Rc::new(int_option(&options.given, &RANGES)?));
    Ok(Some(PLACEHOLDER))
}

fn ranges<T>(support: &Support<T>) -> usize {
    let given = support.options.as_ref().and_then(|o| o.downcast_ref::<i32>());
    given.copied().unwrap_or(RANGES.default) as usize
}

fn too_big(message: impl Into<String>) -> SqlError {
    SqlError::new(states::PROGRAM_LIMIT_EXCEEDED, message)
}

pub(super) fn compress(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let support = context::<GistEntry>(c)?;
    let ranges = ranges(&support);
    let mut entry = support.set();
    if entry.leaf {
        let set = ints::read_set(s, &entry.key)?;
        if set.len() >= 2 * ranges {
            return Err(too_big(format!(
                "input array is too big ({} maximum allowed, {} current), use gist__intbig_ops opclass instead",
                2 * ranges - 1,
                set.len()
            )));
        }
        entry.key = ints::write(s, set)?;
        return Ok(Some(PLACEHOLDER));
    }
    let set = ints::read(s, &entry.key)?;
    if set.len() >= 2 * ranges {
        let made = to_ranges(&set, ranges);
        if elements_of(&made).is_none() {
            return Err(too_big(
                "data is too sparse, recreate index using gist__intbig_ops opclass instead",
            ));
        }
        entry.key = ints::write(s, made.into_iter().flatten().collect())?;
    }
    Ok(Some(PLACEHOLDER))
}

/// Makes a set some ranges that have it: exact ones as far as they are enough, and then without the smallest gaps.
fn to_ranges(set: &[i32], ranges: usize) -> Vec<[i32; 2]> {
    let mut left = set.len() - ranges;
    let mut made: Vec<[i32; 2]> = Vec::new();
    for &value in set.iter().rev() {
        match made.last_mut() {
            Some([start, _]) if left > 0 && start.checked_sub(1) == Some(value) => {
                *start = value;
                left -= 1;
            }
            _ => made.push([value; 2]),
        }
    }
    made.reverse();
    let gap = |i: usize| i64::from(made[i][0]) - i64::from(made[i - 1][1]);
    let mut gaps: Vec<usize> = (1..made.len()).collect();
    gaps.sort_by_key(|i| gap(*i));
    let mut closed = vec![false; made.len()];
    gaps.iter().take(made.len().saturating_sub(ranges)).for_each(|i| closed[*i] = true);
    let mut joined: Vec<[i32; 2]> = Vec::with_capacity(ranges);
    for (range, closed) in made.into_iter().zip(closed) {
        match joined.last_mut() {
            Some(last) if closed => last[1] = range[1],
            _ => joined.push(range),
        }
    }
    joined
}

/// How many elements some ranges have, if they are not too many.
fn elements_of(ranges: &[[i32; 2]]) -> Option<usize> {
    let count: i64 = ranges.iter().map(|[a, b]| i64::from(*b) - i64::from(*a) + 1).sum();
    usize::try_from(count).ok().filter(|_| count <= MAX_ELEMENTS)
}

pub(super) fn decompress(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let support = context::<GistEntry>(c)?;
    let mut entry = support.set();
    let key = ints::read(s, &entry.key)?;
    if key.len() >= 2 * ranges(&support) {
        let (ranges, _) = key.as_chunks::<2>();
        let count = elements_of(ranges).ok_or_else(|| {
            too_big(
                "compressed array is too big, recreate index using gist__intbig_ops opclass instead",
            )
        })?;
        let mut set = Vec::with_capacity(count);
        set.extend(ranges.iter().flat_map(|[a, b]| *a..=*b));
        entry.key = ints::write(s, set)?;
    }
    Ok(Some(PLACEHOLDER))
}

pub(super) fn consistent(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let support = context::<GistConsistent>(c)?;
    let mut data = support.set();
    let key = ints::read(s, &data.key)?;
    let strategy = Strategy::of(c.arg_i16(2)?);
    data.recheck = strategy == Some(Strategy::Same);
    let Some(strategy) = strategy else { return Ok(Some(false.into())) };
    if strategy == Strategy::Query {
        let has = |v| key.binary_search(&v).is_ok();
        let matches = Query::from_datum(c.arg(1)?)?.matches(has, data.leaf)?;
        return Ok(Some(matches.into()));
    }
    let query = ints::read_set(s, c.arg(1)?)?;
    let possible = match strategy {
        Strategy::Overlap => ints::overlap(&key, &query),
        Strategy::Same if data.leaf => key == query,
        // An empty array can be in any page.
        Strategy::Contained => !data.leaf || ints::contains(&query, &key),
        _ => ints::contains(&key, &query),
    };
    Ok(Some(possible.into()))
}

pub(super) fn union(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let support = context::<GistUnion>(c)?;
    let mut all = Vec::new();
    for entry in &support.get().entries {
        all.extend(ints::read(s, entry)?);
    }
    ints::write(s, ints::set(all)).map(Some)
}

pub(super) fn same(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let same = ints::read(s, c.arg(0)?)? == ints::read(s, c.arg(1)?)?;
    context::<GistSame>(c)?.set().same = same;
    Ok(Some(PLACEHOLDER))
}

/// How many elements of the second set the first one has not.
fn growth(set: &[i32], other: &[i32]) -> f32 {
    (other.len() - ints::shared(set, other).count()) as f32
}

pub(super) fn penalty(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let support = context::<GistPenalty>(c)?;
    let mut data = support.set();
    data.penalty = growth(&ints::read(s, &data.original)?, &ints::read(s, &data.new)?);
    Ok(Some(PLACEHOLDER))
}

pub(super) fn pick_split(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let support = context::<GistSplit>(c)?;
    let mut data = support.set();
    let keys = data.entries.iter().map(|k| ints::read(s, k)).collect::<SqlResult<Vec<_>>>()?;
    let splitter = Splitter {
        waste: |a: &Vec<i32>, b: &Vec<i32>| growth(a, b) + growth(b, a),
        growth: |a: &Vec<i32>, b: &Vec<i32>| growth(a, b),
        join: |a: &mut Vec<i32>, b: &Vec<i32>| *a = ints::union(a, b),
        balance: 0.01,
    };
    let [left, right] = splitter.split(&keys);
    data.left_key = Some(ints::write(s, left.key)?);
    data.right_key = Some(ints::write(s, right.key)?);
    (data.left, data.right) = (left.members, right.members);
    Ok(Some(PLACEHOLDER))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ranges_leave_out_the_widest_gaps() {
        assert_eq!(to_ranges(&[1, 2, 3, 10, 11, 20], 3), [[1, 3], [10, 11], [20, 20]]);
        assert_eq!(to_ranges(&[1, 3, 10, 12, 20, 40], 2), [[1, 20], [40, 40]]);
        // Once there are few enough, those of the start stay apart.
        assert_eq!(to_ranges(&[1, 2, 3, 4], 2), [[1, 1], [2, 4]]);
        let ends = [i32::MIN, i32::MAX];
        assert_eq!(to_ranges(&ends, 1), [ends]);
        assert_eq!(elements_of(&[ends]), None);
        assert_eq!(elements_of(&[[-1, 1], [5, 5]]), Some(4));
    }
}
