//! Translated from the second half of commands/analyze.c of the reference (see NOTICE): the statistics of the types that do
//! not have a way of their own.

use teseladb_rel_catalog::lsyscache::get_opcode;
use teseladb_rel_core::ids::pg_statistic as st;
use teseladb_rel_core::{Datum, Oid, Session, SqlResult};

use super::column::{Column, Slot, Stats, Values};
use super::order;
use crate::key::KeyColumn;

/// The values of a column, without the nulls and those too wide.
struct Read {
    nulls: usize,
    wide: usize,
    width: f64,
    values: Vec<Datum>,
}

fn read(column: &Column, values: &Values<'_>) -> Read {
    let mut out = Read { nulls: 0, wide: 0, width: 0.0, values: Vec::new() };
    for value in values.values {
        let Some(value) = value else {
            out.nulls += 1;
            continue;
        };
        if column.varies() {
            out.width += values.width(column, value);
            if values.is_wide(value) {
                out.wide += 1;
                continue;
            }
        }
        out.values.push(value.clone());
    }
    out
}

/// `compute_trivial_stats`.
pub fn trivial(column: &Column, values: &Values<'_>) -> Stats {
    let read = read(column, values);
    let rows = values.values.len();
    Stats {
        null_fraction: (read.nulls as f64 / rows as f64) as f32,
        width: column.mean_width(read.width, rows - read.nulls),
        ..Stats::default()
    }
}

/// `stadistinct` when each value is different from the others.
pub fn all_distinct(null_fraction: f32) -> f32 {
    -(1.0 - f64::from(null_fraction)) as f32
}

/// How many different values there are, as `stadistinct` says it, by the estimator of Haas and Stokes when they are not
/// all in the sample. `once` is how many come once and `more` how many several times.
fn count_distinct(
    values: &Values<'_>,
    (nulls, null_fraction): (usize, f32),
    (once, more): (usize, usize),
    complete: bool,
) -> f32 {
    let total = values.total;
    let distinct = if more == 0 {
        all_distinct(null_fraction)
    } else if complete {
        more as f32
    } else {
        let (f1, d) = (once as f64, (once + more) as f64);
        let sampled = (values.values.len() - nulls) as f64;
        let all = total * (1.0 - f64::from(null_fraction));
        let mut estimate = 0.0;
        if all > 0.0 {
            estimate = (sampled * d) / ((sampled - f1) + f1 * sampled / all);
        }
        // The second limit wins, as in the reference.
        (estimate.max(d).min(all) + 0.5).floor() as f32
    };
    if f64::from(distinct) > 0.1 * total {
        return (-(f64::from(distinct) / total)) as f32;
    }
    distinct
}

/// `analyze_mcv_list`: how many of the most common values are worth keeping: those more common than the rest, beyond what
/// chance gives.
pub fn worth_keeping(
    counts: &[usize],
    distinct: f64,
    null_fraction: f64,
    (sampled, total): (f64, f64),
) -> usize {
    let mut kept = counts.len();
    if sampled == total || total <= 1.0 {
        return kept;
    }
    let distinct = if distinct < 0.0 { -distinct * total } else { distinct };
    let mut sum: f64 = counts.iter().take(kept.saturating_sub(1)).map(|c| *c as f64).sum();
    while kept > 0 {
        let mut share = (1.0 - sum / sampled - null_fraction).clamp(0.0, 1.0);
        let others = distinct - (kept - 1) as f64;
        if others > 1.0 {
            share /= others;
        }
        let count = counts[kept - 1] as f64;
        let expected = total * count / sampled;
        let variance = sampled * expected * (total - expected) * (total - sampled)
            / (total * total * (total - 1.0));
        if count > share * sampled + 2.0 * variance.sqrt() + 0.5 {
            break;
        }
        kept -= 1;
        if kept > 0 {
            sum -= counts[kept - 1] as f64;
        }
    }
    kept
}

/// The slot of the most common values.
fn common(column: &Column, rows: usize, found: Vec<(Datum, usize)>) -> Slot {
    let numbers = found.iter().map(|(_, count)| (*count as f64 / rows as f64) as f32).collect();
    let values = found.into_iter().map(|(value, _)| value).collect();
    Slot {
        kind: st::STATISTIC_KIND_MCV as i16,
        operator: column.equal,
        collation: column.collation,
        numbers: Some(numbers),
        values: Some((column.info.oid, column.info.layout, values)),
    }
}

/// The values that come most, with how many times: a list with those that came once at its end.
struct Track {
    items: Vec<(Datum, usize)>,
    most: usize,
}

impl Track {
    /// Counts a value. `equal` says whether it is one of the list.
    fn add(
        &mut self,
        value: &Datum,
        mut equal: impl FnMut(&Datum) -> SqlResult<bool>,
    ) -> SqlResult<()> {
        let mut first_once = None;
        for j in 0..self.items.len() {
            if equal(&self.items[j].0)? {
                self.count(j);
                return Ok(());
            }
            if first_once.is_none() && self.items[j].1 == 1 {
                first_once = Some(j);
            }
        }
        if self.items.len() == self.most {
            // The last of those that came once leaves its place, if there is one.
            if first_once.is_none() {
                return Ok(());
            }
            self.items.pop();
        }
        let place = first_once.unwrap_or(self.items.len());
        self.items.insert(place, (value.clone(), 1));
        Ok(())
    }

    fn count(&mut self, mut j: usize) {
        self.items[j].1 += 1;
        while j > 0 && self.items[j].1 > self.items[j - 1].1 {
            self.items.swap(j, j - 1);
            j -= 1;
        }
    }
}

/// `compute_distinct_stats`.
pub fn distinct(s: &mut Session, column: &Column, values: &Values<'_>) -> SqlResult<Stats> {
    let read = read(column, values);
    let equal = get_opcode(s, column.equal)?;
    let target = column.target as usize;
    let mut track = Track { items: Vec::new(), most: (2 * target).max(10) };
    for value in &read.values {
        s.check()?;
        track.add(value, |tracked| {
            let args = [Some(value.clone()), Some(tracked.clone())];
            Ok(s.call(equal, column.collation, &args)? == Some(Datum::Bool(true)))
        })?;
    }
    let rows = values.values.len();
    let present = rows - read.nulls;
    let null_fraction = (read.nulls as f64 / rows as f64) as f32;
    let several = track.items.iter().take_while(|(_, count)| *count > 1);
    let (more, sum) = several.fold((0, 0), |(n, sum), (_, count)| (n + 1, sum + count));
    let whole = track.items.len() < track.most && read.wide == 0;
    let complete = whole && more == track.items.len();
    let once = present - sum;
    let distinct = count_distinct(values, (read.nulls, null_fraction), (once, more), complete);
    let kept = if whole && distinct > 0.0 && track.items.len() <= target {
        track.items.len()
    } else {
        let counts: Vec<usize> = track.items.iter().take(target).map(|(_, n)| *n).collect();
        let of = (rows as f64, values.total);
        worth_keeping(&counts, distinct.into(), null_fraction.into(), of)
    };
    let found: Vec<_> = track.items.into_iter().take(kept).collect();
    let slots = if kept > 0 { vec![common(column, rows, found)] } else { Vec::new() };
    let width = column.mean_width(read.width, present);
    Ok(Stats { null_fraction, width, distinct, slots })
}

/// A value that comes several times: where it starts among the sorted ones, and how many times it comes.
#[derive(Clone, Copy)]
struct Tracked {
    first: usize,
    count: usize,
}

/// The runs of equal values among the sorted ones.
struct Runs {
    /// How many different values there are.
    different: usize,
    /// How many come several times.
    more: usize,
    /// The most common of these, `target` at most.
    track: Vec<Tracked>,
}

fn runs(sorted: &[(usize, bool)], target: usize) -> Runs {
    let mut out = Runs { different: 0, more: 0, track: Vec::with_capacity(target) };
    let mut first = 0;
    for i in 0..sorted.len() {
        if sorted.get(i + 1).is_some_and(|(_, same)| *same) {
            continue;
        }
        let count = i + 1 - first;
        out.different += 1;
        if count > 1 {
            out.more += 1;
            let track = &mut out.track;
            let full = track.len() == target;
            if !full || track.last().is_some_and(|t| count > t.count) {
                if full {
                    track.pop();
                }
                let place = track.iter().rposition(|t| count <= t.count).map_or(0, |j| j + 1);
                track.insert(place, Tracked { first, count });
            }
        }
        first = i + 1;
    }
    out
}

/// `compute_scalar_stats`: the values are put in order.
pub fn scalar(s: &mut Session, column: &Column, values: &Values<'_>) -> SqlResult<Stats> {
    let read = read(column, values);
    let rows = values.values.len();
    let present = rows - read.nulls;
    let null_fraction = (read.nulls as f64 / rows as f64) as f32;
    let width = column.mean_width(read.width, present);
    if read.values.is_empty() {
        // All of them are too wide, and are taken as different.
        let distinct = all_distinct(null_fraction);
        return Ok(Stats { null_fraction, width, distinct, slots: Vec::new() });
    }
    let by = KeyColumn::resolve(s, column.info.oid, Oid::INVALID, column.collation, 0)?;
    let keys = order::keys(s, &by, &read.values)?;
    let sorted = order::sorted(&keys);
    s.check()?;
    let target = column.target as usize;
    let Runs { different, more, mut track } = runs(&sorted, target);
    let whole = read.wide == 0;
    let times = (different - more + read.wide, more);
    let complete = whole && more == different;
    let distinct = count_distinct(values, (read.nulls, null_fraction), times, complete);
    let kept = if track.len() == different && whole && distinct > 0.0 {
        different
    } else {
        let counts: Vec<usize> = track.iter().map(|t| t.count).collect();
        let of = (rows as f64, values.total);
        worth_keeping(&counts, distinct.into(), null_fraction.into(), of)
    };
    track.drain(kept..);
    let mut slots = Vec::new();
    let value = |i: usize| read.values[sorted[i].0].clone();
    if kept > 0 {
        let found = track.iter().map(|t| (value(t.first), t.count)).collect();
        slots.push(common(column, rows, found));
    }
    let bins = if different - kept > target { target + 1 } else { different - kept };
    if bins >= 2 {
        track.sort_unstable_by_key(|t| t.first);
        let mut left = Vec::with_capacity(sorted.len());
        let mut from = 0;
        for t in &track {
            left.extend(from..t.first);
            from = t.first + t.count;
        }
        left.extend(from..sorted.len());
        let bounds = spread(left.len(), bins).map(|i| value(left[i])).collect();
        slots.push(Slot {
            kind: st::STATISTIC_KIND_HISTOGRAM as i16,
            operator: column.less,
            collation: column.collation,
            numbers: None,
            values: Some((column.info.oid, column.info.layout, bounds)),
        });
    }
    if sorted.len() > 1 {
        slots.push(Slot {
            kind: st::STATISTIC_KIND_CORRELATION as i16,
            operator: column.less,
            collation: column.collation,
            numbers: Some(vec![correlation(&sorted)]),
            values: None,
        });
    }
    Ok(Stats { null_fraction, width, distinct, slots })
}

/// How much the order of the values is that of the rows.
fn correlation(sorted: &[(usize, bool)]) -> f32 {
    let products: f64 = sorted.iter().enumerate().map(|(i, (at, _))| i as f64 * *at as f64).sum();
    let n = sorted.len() as f64;
    let sum = (n - 1.0) * n / 2.0;
    let squares = (n - 1.0) * n * (2.0 * n - 1.0) / 6.0;
    ((n * products - sum * sum) / (n * squares - sum * sum)) as f32
}

/// The places of `bins` values, from the first to the last of `count`, as far from each other as they can be.
pub fn spread(count: usize, bins: usize) -> impl Iterator<Item = usize> {
    let (step, rest) = ((count - 1) / (bins - 1), (count - 1) % (bins - 1));
    let (mut place, mut part) = (0, 0);
    (0..bins).map(move |_| {
        let now = place;
        place += step;
        part += rest;
        if part >= bins - 1 {
            place += 1;
            part -= bins - 1;
        }
        now
    })
}
