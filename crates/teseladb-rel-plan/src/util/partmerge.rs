//! Translated from the merge of bounds in partitioning/partbounds.c of the reference (see NOTICE): the partitions of a join
//! between two tables whose partitions are not the same, and which partitions of each table meet in each one.

use teseladb_rel_core::{Session, SqlResult};
use teseladb_rel_nodes::partition::{
    BoundDatum, PARTITION_STRATEGY_LIST, PARTITION_STRATEGY_RANGE, PartitionBounds, RangeBound,
    Support, compare_range_bounds,
};
use teseladb_rel_nodes::{Bitmapset, JoinType};

/// One of the two tables.
#[derive(Clone, Copy)]
pub struct Side<'a> {
    /// The bounds of its partitions.
    pub bounds: &'a PartitionBounds,
    /// The partitions with rows.
    pub live: &'a [bool],
}

impl Side<'_> {
    /// `is_dummy_partition`.
    fn is_dummy(&self, part: usize) -> bool {
        !self.live.get(part).copied().unwrap_or(false)
    }

    fn if_live(&self, part: Option<usize>) -> Option<usize> {
        part.filter(|part| !self.is_dummy(*part))
    }
}

/// `partition_bounds_equal`: whether two tables have the same partitions.
pub fn are_equal(a: &PartitionBounds, b: &PartitionBounds) -> bool {
    a.strategy == b.strategy
        && a.datums == b.datums
        && a.moduli == b.moduli
        && a.indexes == b.indexes
        && a.null_index == b.null_index
        && a.default_index == b.default_index
}

/// The partitions of the join.
pub struct Merged {
    /// Their bounds.
    pub bounds: PartitionBounds,
    /// The partitions of the two tables that meet in each one.
    pub pairs: Vec<(Option<usize>, Option<usize>)>,
}

/// `partition_bounds_merge`: `None` when a partition of one of the tables would have to meet several of the other.
pub fn merge_bounds(
    s: &mut Session,
    by: &[Support],
    (outer, inner): (Side<'_>, Side<'_>),
    jointype: JoinType,
) -> SqlResult<Option<Merged>> {
    let defaults =
        (outer.if_live(outer.bounds.default_index), inner.if_live(inner.bounds.default_index));
    let mut merge = Merge {
        outer: Map::new(outer.live.len()),
        inner: Map::new(inner.live.len()),
        next: 0,
        default: None,
        defaults,
        keeps_outer: matches!(
            jointype,
            JoinType::JoinLeft | JoinType::JoinFull | JoinType::JoinAnti
        ),
        keeps_inner: jointype == JoinType::JoinFull,
    };
    let mut found = Bounds::default();
    let null = match outer.bounds.strategy {
        PARTITION_STRATEGY_LIST => {
            if !merge.list(s, by, (outer, inner), &mut found)? {
                return Ok(None);
            }
            merge.nulls(
                outer.if_live(outer.bounds.null_index),
                inner.if_live(inner.bounds.null_index),
            )
        }
        PARTITION_STRATEGY_RANGE => {
            if !merge.range(s, by, (outer, inner), &mut found)? {
                return Ok(None);
            }
            found.indexes.push(None);
            None
        }
        // The remainders of two different moduli meet in too many ways.
        _ => return Ok(None),
    };
    merge.merge_defaults();
    if merge.next == 0 {
        return Ok(None);
    }
    merge.fix_indexes(&mut found.indexes);
    let bounds = PartitionBounds {
        strategy: outer.bounds.strategy,
        datums: found.datums,
        moduli: Vec::new(),
        indexes: found.indexes,
        null_index: null,
        default_index: merge.default,
        interleaved: Bitmapset::new(),
    };
    Ok(Some(Merged { bounds, pairs: merge.pairs() }))
}

/// The bounds found so far.
#[derive(Default)]
struct Bounds {
    datums: Vec<Vec<BoundDatum>>,
    indexes: Vec<Option<usize>>,
}

impl Bounds {
    /// `add_merged_range_bounds`.
    fn add(
        &mut self,
        s: &mut Session,
        by: &[Support],
        (low, high): (RangeBound, RangeBound),
        index: usize,
    ) -> SqlResult<()> {
        // A bound two partitions share is kept once.
        let is_apart = match self.datums.last() {
            None => true,
            Some(last) => {
                let last = RangeBound { index, datums: last.clone(), lower: false };
                let low = RangeBound { lower: false, ..low.clone() };
                compare_range_bounds(s, by, &low, &last)? > 0
            }
        };
        if is_apart {
            self.datums.push(low.datums);
            self.indexes.push(None);
        }
        self.datums.push(high.datums);
        self.indexes.push(Some(index));
        Ok(())
    }
}

/// `PartitionMap`: where each partition of a table goes.
struct Map {
    to: Vec<Option<usize>>,
    /// Whether it already meets one of the other table.
    met: Vec<bool>,
    /// Where it went before it was moved to another place.
    old: Vec<Option<usize>>,
}

impl Map {
    fn new(parts: usize) -> Map {
        Map { to: vec![None; parts], met: vec![false; parts], old: vec![None; parts] }
    }
}

struct Merge {
    outer: Map,
    inner: Map,
    /// How many partitions the join has.
    next: usize,
    /// Its default partition.
    default: Option<usize>,
    /// Those of the two tables.
    defaults: (Option<usize>, Option<usize>),
    /// Whether the rows of each side come out alone too.
    keeps_outer: bool,
    keeps_inner: bool,
}

impl Merge {
    fn new_part(&mut self) -> usize {
        self.next += 1;
        self.next - 1
    }

    /// `merge_matching_partitions`: the partition where two of them meet; `None` when one of them already meets another.
    fn meet(&mut self, outer: usize, inner: usize) -> Option<usize> {
        let met = (self.outer.met[outer], self.inner.met[inner]);
        let to = match (self.outer.to[outer], self.inner.to[inner]) {
            (Some(a), Some(b)) if a == b => return Some(a),
            (Some(a), Some(b)) => {
                if met != (false, false) {
                    return None;
                }
                // Each one was alone in its place, and one of the two is left empty.
                if a < b {
                    self.inner.old[inner] = Some(b);
                } else {
                    self.outer.old[outer] = Some(a);
                }
                a.min(b)
            }
            (None, None) => self.new_part(),
            (Some(a), None) if !met.0 => a,
            (None, Some(b)) if !met.1 => b,
            _ => return None,
        };
        (self.outer.to[outer], self.outer.met[outer]) = (Some(to), true);
        (self.inner.to[inner], self.inner.met[inner]) = (Some(to), true);
        Some(to)
    }

    /// `process_outer_partition`: one of the outer table that no partition of the other meets by its bounds. The outer `None`
    /// is that they cannot be merged; the inner one that its rows find nothing.
    fn outer_alone(&mut self, part: usize) -> Option<Option<usize>> {
        let Some(default) = self.defaults.1 else {
            if !self.keeps_outer {
                return Some(None);
            }
            return Some(Some(match self.outer.to[part] {
                Some(to) => to,
                None => self.outer_place(part),
            }));
        };
        if self.defaults.0.is_some() {
            return None;
        }
        let to = self.meet(part, default)?;
        if self.keeps_inner {
            self.default.get_or_insert(to);
        }
        Some(Some(to))
    }

    /// `process_inner_partition`.
    fn inner_alone(&mut self, part: usize) -> Option<Option<usize>> {
        let Some(default) = self.defaults.0 else {
            if !self.keeps_inner {
                return Some(None);
            }
            return Some(Some(match self.inner.to[part] {
                Some(to) => to,
                None => self.inner_place(part),
            }));
        };
        if self.defaults.1.is_some() {
            return None;
        }
        let to = self.meet(default, part)?;
        if self.keeps_outer {
            self.default.get_or_insert(to);
        }
        Some(Some(to))
    }

    /// `merge_partition_with_dummy`.
    fn outer_place(&mut self, part: usize) -> usize {
        let to = self.new_part();
        self.outer.to[part] = Some(to);
        to
    }

    fn inner_place(&mut self, part: usize) -> usize {
        let to = self.new_part();
        self.inner.to[part] = Some(to);
        to
    }

    /// The part of `merge_list_bounds` that goes through the values. False when they cannot be merged.
    fn list(
        &mut self,
        s: &mut Session,
        by: &[Support],
        (outer, inner): (Side<'_>, Side<'_>),
        found: &mut Bounds,
    ) -> SqlResult<bool> {
        let values = |side: Side<'_>| -> Vec<(Vec<BoundDatum>, usize)> {
            let all = side.bounds.datums.iter().zip(&side.bounds.indexes);
            let live = all.filter_map(|(datums, part)| Some((datums, side.if_live(*part)?)));
            live.map(|(datums, part)| (datums.clone(), part)).collect()
        };
        let (left, right) = (values(outer), values(inner));
        let (mut i, mut j) = (0, 0);
        while i < left.len() || j < right.len() {
            let order = match (left.get(i), right.get(j)) {
                (None, _) => 1,
                (_, None) => -1,
                (Some((a, _)), Some((b, _))) => match (&a[0], &b[0]) {
                    (BoundDatum::Value(a), BoundDatum::Value(b)) => by[0].compare(s, a, b)?,
                    _ => 0,
                },
            };
            let (datums, to) = if order == 0 {
                let to = self.meet(left[i].1, right[j].1).map(Some);
                (i, j) = (i + 1, j + 1);
                (&left[i - 1].0, to)
            } else if order < 0 {
                i += 1;
                (&left[i - 1].0, self.outer_alone(left[i - 1].1))
            } else {
                j += 1;
                (&right[j - 1].0, self.inner_alone(right[j - 1].1))
            };
            let Some(to) = to else { return Ok(false) };
            if let Some(to) = to.filter(|to| self.default != Some(*to)) {
                found.datums.push(datums.clone());
                found.indexes.push(Some(to));
            }
        }
        Ok(true)
    }

    /// The part of `merge_range_bounds` that goes through the ranges.
    fn range(
        &mut self,
        s: &mut Session,
        by: &[Support],
        (outer, inner): (Side<'_>, Side<'_>),
        found: &mut Bounds,
    ) -> SqlResult<bool> {
        let (left, right) = (ranges(outer), ranges(inner));
        let (mut i, mut j) = (0, 0);
        while i < left.len() || j < right.len() {
            let place = match (left.get(i), right.get(j)) {
                (None, _) => Place::After,
                (_, None) => Place::Before,
                (Some(a), Some(b)) => place(s, by, a, b)?,
            };
            let (range, to) = match place {
                Place::Overlap(low, high) => {
                    let (a, b) = (&left[i], &right[j]);
                    let to = self.meet(a.1.index, b.1.index).map(Some);
                    // The part of one that is out of the other could meet the next one, or the default partition.
                    if high > 0
                        && let Some(next) = right.get(j + 1)
                        && compare_range_bounds(s, by, &a.1, &next.0)? > 0
                    {
                        return Ok(false);
                    }
                    if high < 0
                        && let Some(next) = left.get(i + 1)
                        && compare_range_bounds(s, by, &next.0, &b.1)? < 0
                    {
                        return Ok(false);
                    }
                    if self.defaults.0.is_some() && (low > 0 || high < 0)
                        || self.defaults.1.is_some() && (low < 0 || high > 0)
                    {
                        return Ok(false);
                    }
                    (i, j) = (i + 1, j + 1);
                    (self.common(a, b, (low, high)), to)
                }
                Place::Before => {
                    i += 1;
                    (left[i - 1].clone(), self.outer_alone(left[i - 1].1.index))
                }
                Place::After => {
                    j += 1;
                    (right[j - 1].clone(), self.inner_alone(right[j - 1].1.index))
                }
            };
            let Some(to) = to else { return Ok(false) };
            if let Some(to) = to.filter(|to| self.default != Some(*to)) {
                found.add(s, by, range, to)?;
            }
        }
        Ok(true)
    }

    /// `get_merged_range_bounds`: the range of the rows two partitions give together.
    fn common(&self, outer: &Range, inner: &Range, (low, high): (i32, i32)) -> Range {
        let (takes_low, takes_high) = match (self.keeps_outer, self.keeps_inner) {
            (false, _) => (low > 0, high < 0),
            (true, false) => (true, true),
            (true, true) => (low < 0, high > 0),
        };
        let pick = |outer_is_it: bool, a: &RangeBound, b: &RangeBound| {
            if outer_is_it { a.clone() } else { b.clone() }
        };
        (pick(takes_low, &outer.0, &inner.0), pick(takes_high, &outer.1, &inner.1))
    }

    /// `merge_null_partitions`: the partition of the nulls, which meet nothing.
    fn nulls(&mut self, outer: Option<usize>, inner: Option<usize>) -> Option<usize> {
        let outer = outer.filter(|part| self.outer.to[*part].is_none());
        let inner = inner.filter(|part| self.inner.to[*part].is_none());
        match (outer, inner) {
            (Some(outer), None) if self.keeps_outer => Some(self.outer_place(outer)),
            (None, Some(inner)) if self.keeps_inner => Some(self.inner_place(inner)),
            (Some(outer), Some(inner)) if self.keeps_outer => self.meet(outer, inner),
            _ => None,
        }
    }

    /// `merge_default_partitions`.
    fn merge_defaults(&mut self) {
        match self.defaults {
            (Some(outer), None) if self.keeps_outer && self.outer.to[outer].is_none() => {
                self.default = Some(self.outer_place(outer));
            }
            (None, Some(inner)) if self.keeps_inner && self.inner.to[inner].is_none() => {
                self.default = Some(self.inner_place(inner));
            }
            (Some(outer), Some(inner)) => self.default = self.meet(outer, inner),
            _ => {}
        }
    }

    /// `fix_merged_indexes`: the values that went to a partition that was moved to another one.
    fn fix_indexes(&self, indexes: &mut [Option<usize>]) {
        let mut moved = vec![None; self.next];
        for map in [&self.outer, &self.inner] {
            for (old, new) in map.old.iter().zip(&map.to) {
                if let Some(old) = old {
                    moved[*old] = *new;
                }
            }
        }
        for index in indexes {
            if let Some(new) = index.and_then(|index| moved[index]) {
                *index = Some(new);
            }
        }
    }

    /// `generate_matching_part_pairs`.
    fn pairs(&self) -> Vec<(Option<usize>, Option<usize>)> {
        let mut pairs = vec![(None, None); self.next];
        for (part, to) in self.outer.to.iter().enumerate() {
            if let Some(to) = to {
                pairs[*to].0 = Some(part);
            }
        }
        for (part, to) in self.inner.to.iter().enumerate() {
            if let Some(to) = to {
                pairs[*to].1 = Some(part);
            }
        }
        // One without either was left empty when its partition moved.
        pairs.retain(|pair| *pair != (None, None));
        pairs
    }
}

/// The two bounds of a partition.
type Range = (RangeBound, RangeBound);

/// `get_range_partition`: the partitions of a range with rows, in order.
fn ranges(side: Side<'_>) -> Vec<Range> {
    let bounds = side.bounds;
    let mut found = Vec::new();
    for at in 1..bounds.datums.len() {
        let Some(part) = side.if_live(bounds.indexes[at]) else { continue };
        let bound =
            |at: usize, lower| RangeBound { index: part, datums: bounds.datums[at].clone(), lower };
        found.push((bound(at - 1, true), bound(at, false)));
    }
    found
}

/// Where a range is by another: before it, after it, or over a part of it, and then how their bounds compare.
enum Place {
    Before,
    After,
    Overlap(i32, i32),
}

/// `compare_range_partitions`.
fn place(s: &mut Session, by: &[Support], a: &Range, b: &Range) -> SqlResult<Place> {
    if compare_range_bounds(s, by, &a.1, &b.0)? < 0 {
        return Ok(Place::Before);
    }
    if compare_range_bounds(s, by, &a.0, &b.1)? > 0 {
        return Ok(Place::After);
    }
    let low = compare_range_bounds(s, by, &a.0, &b.0)?;
    Ok(Place::Overlap(low, compare_range_bounds(s, by, &a.1, &b.1)?))
}
