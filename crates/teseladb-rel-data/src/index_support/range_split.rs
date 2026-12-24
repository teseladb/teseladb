//! How a page of an index of ranges is split in two. Translated from utils/adt/rangetypes_gist.c of the reference (see
//! NOTICE).

use std::cell::RefCell;
use std::cmp::Ordering;

use teseladb_rel_core::index_support::{GistSplit, PLACEHOLDER, context};
use teseladb_rel_core::{Datum, FnCall, Session, SqlError, SqlResult};

use super::range_gist::{cover, distance};
use crate::range::{self, Bound, Range, RangeInfo};
use crate::support::qsort::qsort;

/// The classes of ranges, which are kept in different pages. The first three go together.
const NORMAL: usize = 0;
const LOWER_INFINITE: usize = 1;
const UPPER_INFINITE: usize = 2;
const CONTAINS_EMPTY: usize = 4;
const EMPTY: usize = 8;
const CLASSES: usize = 9;

/// The part of the entries that the smaller page has to have more than.
const LIMIT_RATIO: f64 = 0.3;

fn class(range: &Range) -> usize {
    if range.empty {
        return EMPTY;
    }
    let mark = |yes: bool, class: usize| if yes { class } else { NORMAL };
    mark(range.lower.value.is_none(), LOWER_INFINITE)
        | mark(range.upper.value.is_none(), UPPER_INFINITE)
        | mark(range.contains_empty, CONTAINS_EMPTY)
}

/// One of the two pages.
#[derive(Default)]
struct Page {
    places: Vec<usize>,
    key: Option<Range>,
}

struct Split<'a> {
    s: &'a mut Session,
    t: &'a RangeInfo,
    ranges: &'a [Range],
    left: Page,
    right: Page,
}

/// Sorts some values as the reference leaves them, with a comparison that can fail.
pub(super) fn sort<T>(
    s: &mut Session,
    values: &mut [T],
    compare: impl Fn(&mut Session, &T, &T) -> SqlResult<Ordering>,
) -> SqlResult<()> {
    let session = RefCell::new(s);
    let error: RefCell<Option<SqlError>> = RefCell::new(None);
    qsort(values, &|a, b| {
        if error.borrow().is_some() {
            return Ordering::Equal;
        }
        compare(&mut session.borrow_mut(), a, b).unwrap_or_else(|e| {
            *error.borrow_mut() = Some(e);
            Ordering::Equal
        })
    });
    error.into_inner().map_or(Ok(()), Err)
}

/// The best way to split found so far.
struct Best {
    right_lower: Bound,
    left_upper: Bound,
    ratio: f32,
    overlap: f32,
    /// How many of the entries that fit in both pages go to the left one.
    common_left: usize,
}

impl Split<'_> {
    fn place(&mut self, n: usize, on_left: bool) -> SqlResult<()> {
        let page = if on_left { &mut self.left } else { &mut self.right };
        let range = &self.ranges[n];
        page.key = Some(match &page.key {
            Some(key) => cover(self.s, self.t, key, range)?,
            None => range.clone(),
        });
        page.places.push(n);
        Ok(())
    }

    fn compare(&mut self, a: &Bound, b: &Bound) -> SqlResult<Ordering> {
        self.t.compare_bounds(self.s, a, b)
    }

    /// Half of the entries to each page, as they are.
    fn in_halves(&mut self) -> SqlResult<()> {
        let half = (self.ranges.len() - 1) / 2;
        (0..self.ranges.len()).try_for_each(|n| self.place(n, n < half))
    }

    /// Half to each page by the only bound they have.
    fn by_bound(&mut self, bound: fn(&Range) -> &Bound) -> SqlResult<()> {
        let mut order: Vec<usize> = (0..self.ranges.len()).collect();
        let (t, ranges) = (self.t, self.ranges);
        sort(self.s, &mut order, |s, a, b| {
            t.compare_bounds(s, bound(&ranges[*a]), bound(&ranges[*b]))
        })?;
        let half = order.len() / 2;
        order.into_iter().enumerate().try_for_each(|(at, n)| self.place(n, at < half))
    }

    /// Ranges of several classes: whole classes go to each page.
    fn by_class(&mut self, counts: &[usize; CLASSES]) -> SqlResult<()> {
        let mut on_right = [false; CLASSES];
        if counts[NORMAL] > 0 {
            on_right[NORMAL] = true;
        } else {
            let total = self.ranges.len();
            let finite = [NORMAL, CONTAINS_EMPTY, EMPTY];
            let full = [NORMAL, LOWER_INFINITE, UPPER_INFINITE, LOWER_INFINITE | UPPER_INFINITE];
            let count = |classes: &[usize]| classes.iter().map(|c| counts[*c]).sum::<usize>();
            let (finites, fulls) = (count(&finite), count(&full));
            let apart = |some: usize| some > 0 && some < total;
            let skew = |some: usize| some.abs_diff(total - some);
            if apart(finites) && skew(finites) <= skew(fulls) {
                finite.iter().for_each(|c| on_right[*c] = true);
            } else if apart(fulls) {
                full.iter().for_each(|c| on_right[*c] = true);
            } else {
                on_right[biggest(counts)] = true;
            }
        }
        (0..self.ranges.len()).try_for_each(|n| self.place(n, !on_right[class(&self.ranges[n])]))
    }

    /// Compares a way to split with the best one. From `least` to `most` entries can go to the left page.
    fn consider(
        &mut self,
        best: &mut Option<Best>,
        (right_lower, least): (&Bound, usize),
        (left_upper, most): (&Bound, usize),
    ) -> SqlResult<()> {
        let total = self.ranges.len();
        let left = if least >= total.div_ceil(2) { least } else { most.min(total / 2) };
        let ratio = left.min(total - left) as f32 / total as f32;
        if f64::from(ratio) <= LIMIT_RATIO {
            return Ok(());
        }
        let far = match (&left_upper.value, &right_lower.value) {
            (Some(high), Some(low)) => distance(self.s, self.t, high, low)?,
            _ => None,
        };
        let overlap = far.map_or(most as f32 - least as f32, |far| far as f32);
        let is_better = best
            .as_ref()
            .is_none_or(|b| overlap < b.overlap || overlap == b.overlap && ratio > b.ratio);
        if is_better {
            let (right_lower, left_upper) = (right_lower.clone(), left_upper.clone());
            let common_left = most - left;
            *best = Some(Best { right_lower, left_upper, ratio, overlap, common_left });
        }
        Ok(())
    }

    /// Looks for the pair of ranges, one from the start and another to the end of them all, that have every entry between
    /// the two and overlap least.
    fn best(&mut self) -> SqlResult<Option<Best>> {
        let (t, ranges) = (self.t, self.ranges);
        let mut by_lower: Vec<&Range> = ranges.iter().collect();
        let mut by_upper = by_lower.clone();
        sort(self.s, &mut by_lower, |s, a, b| t.compare_bounds(s, &a.lower, &b.lower))?;
        sort(self.s, &mut by_upper, |s, a, b| t.compare_bounds(s, &a.upper, &b.upper))?;
        let count = ranges.len();
        let mut best = None;

        // Each start of the right one, with the first end the left one can have.
        let (mut least, mut most) = (0, 0);
        let (mut right_lower, mut left_upper) = (&by_lower[0].lower, &by_upper[0].lower);
        loop {
            while least < count && self.compare(right_lower, &by_lower[least].lower)?.is_eq() {
                if self.compare(&by_lower[least].upper, left_upper)?.is_gt() {
                    left_upper = &by_lower[least].upper;
                }
                least += 1;
            }
            if least >= count {
                break;
            }
            right_lower = &by_lower[least].lower;
            while most < count && self.compare(&by_upper[most].upper, left_upper)?.is_le() {
                most += 1;
            }
            self.consider(&mut best, (right_lower, least), (left_upper, most))?;
        }

        // Each end of the left one, with the last start the right one can have.
        let (mut least, mut most) = (count, count);
        (right_lower, left_upper) = (&by_lower[count - 1].upper, &by_upper[count - 1].upper);
        loop {
            while most > 0 && self.compare(left_upper, &by_upper[most - 1].upper)?.is_eq() {
                if self.compare(&by_upper[most - 1].lower, right_lower)?.is_lt() {
                    right_lower = &by_upper[most - 1].lower;
                }
                most -= 1;
            }
            if most == 0 {
                break;
            }
            left_upper = &by_upper[most - 1].upper;
            while least > 0 && self.compare(&by_lower[least - 1].lower, right_lower)?.is_ge() {
                least -= 1;
            }
            self.consider(&mut best, (right_lower, least), (left_upper, most))?;
        }
        Ok(best)
    }

    /// Ordinary ranges: two pages that overlap little and have a like number of entries.
    fn by_both_bounds(&mut self) -> SqlResult<()> {
        let Some(best) = self.best()? else { return self.in_halves() };
        // Those that fit in both, by how much closer they are to one than to the other.
        let mut common: Vec<(usize, f64)> = Vec::new();
        for (n, range) in self.ranges.iter().enumerate() {
            if self.compare(&range.upper, &best.left_upper)?.is_gt() {
                self.place(n, false)?;
            } else if self.compare(&range.lower, &best.right_lower)?.is_lt() {
                self.place(n, true)?;
            } else {
                common.push((n, self.delta(range, &best)?));
            }
        }
        qsort(&mut common, &|a, b| a.1.partial_cmp(&b.1).unwrap_or(Ordering::Equal));
        for (at, (n, _)) in common.into_iter().enumerate() {
            self.place(n, at < best.common_left)?;
        }
        Ok(())
    }

    fn delta(&mut self, range: &Range, best: &Best) -> SqlResult<f64> {
        let mut far = |high: &Bound, low: &Bound| match (&high.value, &low.value) {
            (Some(high), Some(low)) => {
                Ok::<_, SqlError>(distance(self.s, self.t, high, low)?.unwrap_or(0.0))
            }
            _ => Ok(0.0),
        };
        Ok(far(&range.lower, &best.right_lower)? - far(&best.left_upper, &range.upper)?)
    }
}

/// The class with the most ranges.
fn biggest(counts: &[usize; CLASSES]) -> usize {
    (0..CLASSES).fold(0, |best, n| if counts[n] > counts[best] { n } else { best })
}

/// `range_gist_picksplit`.
pub(super) fn pick_split(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let support = context::<GistSplit>(call)?;
    let mut data = support.set();
    let Some(first) = data.entries.first() else {
        return Err(SqlError::internal("a split of no ranges"));
    };
    let t = range::take_apart(s, first)?.0;
    let read = |value: &Datum| Range::from_datum(value, &t);
    let ranges = data.entries.iter().map(read).collect::<SqlResult<Vec<_>>>()?;
    let mut counts = [0; CLASSES];
    ranges.iter().for_each(|range| counts[class(range)] += 1);

    let mut split =
        Split { s, t: &t, ranges: &ranges, left: Page::default(), right: Page::default() };
    if counts.iter().filter(|n| **n > 0).count() > 1 {
        split.by_class(&counts)?;
    } else {
        match biggest(&counts) & !CONTAINS_EMPTY {
            NORMAL => split.by_both_bounds()?,
            LOWER_INFINITE => split.by_bound(|range| &range.upper)?,
            UPPER_INFINITE => split.by_bound(|range| &range.lower)?,
            _ => split.in_halves()?,
        }
    }
    let (left, right) = (split.left, split.right);
    let key = |page: &Page| page.key.as_ref().map(|key| key.to_datum(&t)).transpose();
    (data.left_key, data.right_key) = (key(&left)?, key(&right)?);
    (data.left, data.right) = (left.places, right.places);
    Ok(Some(PLACEHOLDER))
}
