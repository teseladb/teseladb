//! The bounds of the partitions of a table, and the searches in them. Translated from partitioning/partbounds.c of the
//! reference (see NOTICE): the part that reads bounds, not the one that checks new ones.

use std::cmp::Ordering;
use std::rc::Rc;

use teseladb_rel_core::{Datum, FnCall, FnInfo, FnState, Oid, Session, SqlError, SqlResult};

use super::{
    PARTITION_STRATEGY_HASH, PARTITION_STRATEGY_LIST, PARTITION_STRATEGY_RANGE, PartitionKey,
};
use crate::{Bitmapset, Const, Node, PartitionBoundSpec, PartitionRangeDatumKind};

/// The seed every key of a hash partitioned table is hashed with.
const HASH_PARTITION_SEED: u64 = 0x7a5b_2236_7996_dcfd;

/// The function that compares, or hashes, a column of the key, with its collation.
#[derive(Clone, Debug)]
pub struct Support {
    /// The function.
    pub function: Rc<FnInfo>,
    /// The collation it is called with.
    pub collation: Oid,
}

impl Support {
    fn call(&self, s: &mut Session, args: &[Option<Datum>]) -> SqlResult<Datum> {
        let info = &self.function;
        let mut state = FnState::default();
        let mut call = FnCall { args, collation: self.collation, info, state: &mut state };
        s.invoke(&mut call)?
            .ok_or_else(|| SqlError::internal(format!("function {} returned NULL", info.oid)))
    }

    /// Compares two values: negative, 0 or positive.
    pub fn compare(&self, s: &mut Session, a: &Datum, b: &Datum) -> SqlResult<i32> {
        self.call(s, &[Some(a.clone()), Some(b.clone())])?.as_i32()
    }

    /// The hash of a value for the partitions.
    pub fn hash(&self, s: &mut Session, value: &Datum) -> SqlResult<u64> {
        let seed = Datum::Int8(HASH_PARTITION_SEED as i64);
        Ok(self.call(s, &[Some(value.clone()), Some(seed)])?.as_i64()? as u64)
    }
}

/// One column of a bound. The variants are in the order of the values they stand for.
#[derive(Clone, Debug, PartialEq)]
pub enum BoundDatum {
    /// `MINVALUE`.
    Min,
    /// A value.
    Value(Datum),
    /// `MAXVALUE`.
    Max,
}

impl BoundDatum {
    fn rank(&self) -> i32 {
        match self {
            BoundDatum::Min => -1,
            BoundDatum::Value(_) => 0,
            BoundDatum::Max => 1,
        }
    }
}

/// A bound of a range partition.
#[derive(Clone, Debug)]
pub struct RangeBound {
    /// The place of its partition in the list the bounds were made from.
    pub index: usize,
    /// Its columns.
    pub datums: Vec<BoundDatum>,
    /// Whether it is the lower one, which is inclusive.
    pub lower: bool,
}

/// The bounds of all the partitions of a table. A partition is named by its place in the order of the bounds.
#[derive(Clone, Debug)]
pub struct PartitionBounds {
    /// How the table is partitioned: `l`, `r` or `h`.
    pub strategy: u8,
    /// The bounds in order: a value for each entry of a list, or the columns of a bound of a range.
    pub datums: Vec<Vec<BoundDatum>>,
    /// The modulus and the remainder of each hash partition, in order.
    pub moduli: Vec<(i32, i32)>,
    /// The partition of each value of a list; of the values below each bound of a range, with one more for the values
    /// above the last one; or of each remainder of the greatest modulus. `None` where no partition was made.
    pub indexes: Vec<Option<usize>>,
    /// The partition that takes nulls, in a list.
    pub null_index: Option<usize>,
    /// The default partition.
    pub default_index: Option<usize>,
    /// The partitions of a list whose values lie among those of others.
    pub interleaved: Bitmapset,
}

/// The constant of a bound.
pub(super) fn constant(node: &Node) -> SqlResult<&Const> {
    match node {
        Node::Const(value) => Ok(value),
        other => Err(SqlError::internal(format!("a bound holds a {}", other.tag()))),
    }
}

/// Sorts with a comparison that can fail.
fn sorted<T>(
    items: Vec<T>,
    mut compare: impl FnMut(&T, &T) -> SqlResult<Ordering>,
) -> SqlResult<Vec<T>> {
    let mut out: Vec<T> = Vec::with_capacity(items.len());
    for item in items {
        let (mut low, mut high) = (0, out.len());
        while low < high {
            let middle = usize::midpoint(low, high);
            if compare(&out[middle], &item)?.is_le() {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        out.insert(low, item);
    }
    Ok(out)
}

impl PartitionBounds {
    /// The bounds of the partitions with these definitions, and the place of each one in the order of the bounds.
    pub fn new(
        s: &mut Session,
        key: &PartitionKey,
        specs: &[Rc<PartitionBoundSpec>],
    ) -> SqlResult<(PartitionBounds, Vec<usize>)> {
        if specs.iter().any(|spec| spec.strategy != key.strategy) {
            return Err(SqlError::internal("invalid strategy in partition bound spec"));
        }
        let mut bounds = PartitionBounds {
            strategy: key.strategy,
            datums: Vec::new(),
            moduli: Vec::new(),
            indexes: Vec::new(),
            null_index: None,
            default_index: None,
            interleaved: Bitmapset::new(),
        };
        let mut places = Places { of: vec![None; specs.len()], next: 0 };
        match key.strategy {
            PARTITION_STRATEGY_HASH => bounds.hash(specs, &mut places),
            PARTITION_STRATEGY_LIST => bounds.list(s, key, specs, &mut places)?,
            _ => bounds.range(s, key, specs, &mut places)?,
        }
        let of = places.of.into_iter().map(|p| {
            p.ok_or_else(|| SqlError::internal("a partition has no place among the bounds"))
        });
        Ok((bounds, of.collect::<SqlResult<_>>()?))
    }

    fn hash(&mut self, specs: &[Rc<PartitionBoundSpec>], places: &mut Places) {
        let mut found: Vec<_> =
            specs.iter().enumerate().map(|(i, b)| (b.modulus, b.remainder, i)).collect();
        found.sort_unstable();
        let greatest = found.last().map_or(0, |b| b.0) as usize;
        self.indexes = vec![None; greatest];
        for (place, (modulus, remainder, original)) in found.into_iter().enumerate() {
            self.moduli.push((modulus, remainder));
            for at in (remainder as usize..greatest).step_by(modulus.max(1) as usize) {
                self.indexes[at] = Some(place);
            }
            places.of[original] = Some(place);
        }
    }

    fn list(
        &mut self,
        s: &mut Session,
        key: &PartitionKey,
        specs: &[Rc<PartitionBoundSpec>],
        places: &mut Places,
    ) -> SqlResult<()> {
        let (mut values, mut null, mut default) = (Vec::new(), None, None);
        for (i, spec) in specs.iter().enumerate() {
            if spec.is_default {
                default = Some(i);
                continue;
            }
            for value in &spec.listdatums {
                match &constant(value)?.constvalue {
                    Some(value) => values.push((value.clone(), i)),
                    None if null.is_some() => {
                        return Err(SqlError::internal("found null more than once"));
                    }
                    None => null = Some(i),
                }
            }
        }
        let by = &key.support[0];
        for (value, original) in sorted(values, |a, b| Ok(by.compare(s, &a.0, &b.0)?.cmp(&0)))? {
            self.datums.push(vec![BoundDatum::Value(value)]);
            self.indexes.push(Some(places.take(original)));
        }
        self.null_index = null.map(|i| places.take(i));
        self.default_index = default.map(|i| places.take(i));
        self.find_interleaved(specs.len());
        Ok(())
    }

    /// Marks the partitions of a list that hold values among those of others, and with them the default one.
    fn find_interleaved(&mut self, partitions: usize) {
        if partitions < 2 {
            return;
        }
        let special =
            usize::from(self.null_index.is_some()) + usize::from(self.default_index.is_some());
        if self.datums.len() + special != partitions {
            let mut last = None;
            for index in &self.indexes {
                if let Some(at) = *index
                    && (*index < last || *index == self.null_index)
                {
                    self.interleaved.insert(at);
                }
                last = *index;
            }
        }
        if let Some(default) = self.default_index {
            self.interleaved.insert(default);
        }
    }

    fn range(
        &mut self,
        s: &mut Session,
        key: &PartitionKey,
        specs: &[Rc<PartitionBoundSpec>],
        places: &mut Places,
    ) -> SqlResult<()> {
        let (mut all, mut default) = (Vec::new(), None);
        for (i, spec) in specs.iter().enumerate() {
            if spec.is_default {
                default = Some(i);
                continue;
            }
            all.push(RangeBound::new(i, &spec.lowerdatums, true)?);
            all.push(RangeBound::new(i, &spec.upperdatums, false)?);
        }
        let all = sorted(all, |a, b| Ok(compare_range_bounds(s, &key.support, a, b)?.cmp(&0)))?;
        let mut last: Option<RangeBound> = None;
        for bound in all {
            // A boundary two partitions share is kept once, as the upper bound of the first one.
            let distinct = match &last {
                None => true,
                Some(last) => {
                    let last = RangeBound { lower: bound.lower, ..last.clone() };
                    compare_range_bounds(s, &key.support, &bound, &last)? != 0
                }
            };
            if distinct {
                self.datums.push(bound.datums.clone());
                self.indexes.push((!bound.lower).then(|| places.take(bound.index)));
            }
            last = Some(bound);
        }
        self.indexes.push(None);
        self.default_index = default.map(|i| places.take(i));
        Ok(())
    }

    /// Whether the partitions in `live`, read in their order, give the rows in the order of the key.
    pub fn are_ordered(&self, live: &Bitmapset) -> bool {
        match self.strategy {
            PARTITION_STRATEGY_RANGE => !self.default_index.is_some_and(|i| live.contains(i)),
            PARTITION_STRATEGY_LIST => !live.overlaps(&self.interleaved),
            _ => false,
        }
    }

    /// The last value of a list not above this one, -1 if there is none, and whether they are equal.
    pub fn search_list(
        &self,
        s: &mut Session,
        by: &Support,
        value: &Datum,
    ) -> SqlResult<(isize, bool)> {
        self.search(|at| match &self.datums[at][0] {
            BoundDatum::Value(bound) => by.compare(s, bound, value),
            other => Ok(other.rank()),
        })
        .map(|(at, last)| (at, last == 0))
    }

    /// The last bound of a range not above the first columns of a key, -1 if there is none, and whether they are equal.
    pub fn search_range(
        &self,
        s: &mut Session,
        by: &[Support],
        values: &[Datum],
    ) -> SqlResult<(isize, bool)> {
        self.search(|at| compare_to_values(s, by, &self.datums[at], values))
            .map(|(at, last)| (at, last == 0))
    }

    /// The last bound of a range not above another, -1 if there is none. The second is 0 if they are equal, and if not
    /// the column in which the last bound compared differs, from 1, negative if it was below.
    pub fn search_bound(
        &self,
        s: &mut Session,
        by: &[Support],
        probe: &RangeBound,
    ) -> SqlResult<(isize, i32)> {
        self.search(|at| {
            let bound = (&self.datums[at][..], self.indexes[at].is_none());
            compare_columns(s, by, bound, (&probe.datums, probe.lower))
        })
    }

    /// The last pair of modulus and remainder not above this one, -1 if there is none.
    pub fn search_hash(&self, modulus: i32, remainder: i32) -> isize {
        self.moduli.partition_point(|b| *b <= (modulus, remainder)) as isize - 1
    }

    fn search(&self, mut compare: impl FnMut(usize) -> SqlResult<i32>) -> SqlResult<(isize, i32)> {
        let (mut low, mut high, mut last) = (-1isize, self.datums.len() as isize - 1, 1);
        while low < high {
            let middle = (low + high + 1) / 2;
            last = compare(middle as usize)?;
            if last > 0 {
                high = middle - 1;
                continue;
            }
            low = middle;
            if last == 0 {
                break;
            }
        }
        Ok((low, last))
    }
}

/// The places given to the partitions, in the order in which they are first met.
struct Places {
    of: Vec<Option<usize>>,
    next: usize,
}

impl Places {
    fn take(&mut self, original: usize) -> usize {
        *self.of[original].get_or_insert_with(|| {
            self.next += 1;
            self.next - 1
        })
    }
}

impl RangeBound {
    /// The bound of a definition, whose columns are `PartitionRangeDatum`.
    pub fn new(index: usize, datums: &[Node], lower: bool) -> SqlResult<RangeBound> {
        let datums = datums.iter().map(|node| {
            let Node::PartitionRangeDatum(datum) = node else {
                return Err(SqlError::internal(format!("a bound holds a {}", node.tag())));
            };
            Ok(match datum.kind {
                PartitionRangeDatumKind::PartitionRangeDatumMinvalue => BoundDatum::Min,
                PartitionRangeDatumKind::PartitionRangeDatumMaxvalue => BoundDatum::Max,
                PartitionRangeDatumKind::PartitionRangeDatumValue => {
                    let value = datum.value.as_ref().map(constant).transpose()?;
                    let value = value.and_then(|v| v.constvalue.clone());
                    BoundDatum::Value(
                        value.ok_or_else(|| SqlError::internal("invalid range bound datum"))?,
                    )
                }
            })
        });
        Ok(RangeBound { index, datums: datums.collect::<SqlResult<_>>()?, lower })
    }
}

/// Compares two bounds: 0 if they are equal, or the column in which they differ, from 1, negative if the first is below.
/// Of two bounds with the same columns the upper one, which is exclusive, is below the lower one.
pub fn compare_range_bounds(
    s: &mut Session,
    by: &[Support],
    a: &RangeBound,
    b: &RangeBound,
) -> SqlResult<i32> {
    compare_columns(s, by, (&a.datums, a.lower), (&b.datums, b.lower))
}

fn compare_columns(
    s: &mut Session,
    by: &[Support],
    (a, a_lower): (&[BoundDatum], bool),
    (b, b_lower): (&[BoundDatum], bool),
) -> SqlResult<i32> {
    let mut column = 0;
    for (by, (a, b)) in by.iter().zip(a.iter().zip(b)) {
        column += 1;
        let found = match (a, b) {
            (BoundDatum::Value(a), BoundDatum::Value(b)) => by.compare(s, a, b)?.signum(),
            // The columns after an infinite one say nothing.
            _ if a.rank() == b.rank() => break,
            _ => a.rank().cmp(&b.rank()) as i32,
        };
        if found != 0 {
            return Ok(found * column);
        }
    }
    Ok(match (a_lower, b_lower) {
        (true, false) => column,
        (false, true) => -column,
        _ => 0,
    })
}

/// Compares a bound with the first columns of a key: negative if the bound is below.
pub fn compare_to_values(
    s: &mut Session,
    by: &[Support],
    bound: &[BoundDatum],
    values: &[Datum],
) -> SqlResult<i32> {
    for (by, (bound, value)) in by.iter().zip(bound.iter().zip(values)) {
        let found = match bound {
            BoundDatum::Value(bound) => by.compare(s, bound, value)?,
            infinite => infinite.rank(),
        };
        if found != 0 {
            return Ok(found);
        }
    }
    Ok(0)
}

/// The hash of a key that decides its partition. Nulls do not count.
pub fn hash_values(s: &mut Session, by: &[Support], values: &[Option<Datum>]) -> SqlResult<u64> {
    let mut hash = 0u64;
    for (by, value) in by.iter().zip(values) {
        if let Some(value) = value {
            hash = combine(hash, by.hash(s, value)?);
        }
    }
    Ok(hash)
}

/// Joins the hash of one more column.
pub fn combine(hash: u64, next: u64) -> u64 {
    hash ^ next.wrapping_add(0x49a0_f4dd_15e5_a8e3).wrapping_add(hash << 54).wrapping_add(hash >> 7)
}
