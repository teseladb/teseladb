//! The bounds of the keys of a hash join's build side (025 FR-052): once the build side is whole, the least and the
//! greatest value of each of its key columns, and its values when they are few, go to the leaf fragments that still
//! read the probe side, which drop the rows outside them and rule out the blocks whose zone maps fall outside.
//!
//! The values are compared in the node's row format, the order the join's own keys are compared in: a probe row whose
//! key is outside the bounds of the build side has no build row with an equal key. Nulls are left out: a null key
//! matches nothing unless nulls are equal, and a join whose nulls are equal sends no bounds.

use std::collections::BTreeSet;
use std::fmt;
use std::rc::Rc;

use teseladb_columns::array::{Array, ArrayRef, ArrowNumericType, PrimitiveArray};
use teseladb_columns::compute::arith::aggregate::{max, min};
use teseladb_columns::downcast_integer_array;
use teseladb_columns::row::{OwnedRow, RowConverter, SortField};
use teseladb_sqlplan::common::{Result, ScalarValue, SqlError};

use super::{BuildSide, JoinType};
use crate::error::Invariant;

/// The most distinct values of a build key column that travel as a list besides its bounds: the original's
/// `hash_join_inlist_pushdown_max_distinct_values`.
pub const MOST_IN_VALUES: usize = 150;

/// The most bytes the keys of a build side may take for its values to travel as lists: the original's
/// `hash_join_inlist_pushdown_max_size`, which it weighs on the arrays of every key of the build side. Here every
/// key that is not null weighs its bytes in the row format the join compares keys in (a 64-bit integer, 9).
pub const MOST_IN_BYTES: usize = 128 * 1024;

/// The bounds of one key column of a build side, for the column of the probe side it is compared with.
#[derive(Debug, Clone, PartialEq)]
pub struct KeyBounds {
    /// The name of the key column on the probe side.
    pub column: String,
    /// The least value of the build side's keys; `None` when the build side has no key that is not null.
    pub low: Option<ScalarValue>,
    /// The greatest value of the build side's keys; `None` when the build side has no key that is not null.
    pub high: Option<ScalarValue>,
    /// Every value of the build side's keys, when they are at most [`MOST_IN_VALUES`]; empty when it has none.
    pub values: Option<Vec<ScalarValue>>,
}

/// Where a hash join sends the bounds of its build side's keys once the build side is whole, a [`KeyBounds`] per key
/// column: the coordinator's sender of dynamic filters to the fragments of the probe side.
#[derive(Clone)]
pub struct BoundsSink(pub Rc<dyn Fn(&[KeyBounds])>);

impl fmt::Debug for BoundsSink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("BoundsSink")
    }
}

/// Whether the probe rows of a join whose keys no build row has may be dropped before the join sees them: those of
/// a join that never gives a probe row without a match (an inner join, a semi join, an outer join on the build side
/// only, a semi or anti join that builds its left side, whose probe rows only mark build rows), whose null keys
/// match nothing and that is not a cross join.
pub fn drops_unmatched_probe_rows(
    kind: JoinType,
    build: BuildSide,
    null_equal: bool,
    null_aware: bool,
) -> bool {
    if null_equal || null_aware {
        return false;
    }
    match (kind, build) {
        (JoinType::Inner | JoinType::Semi, _) => true,
        // The left side builds: the right rows probe, and they come out only with a match.
        (JoinType::Left | JoinType::Anti, BuildSide::Left) => true,
        // The right side builds: the left rows probe, and a right join gives them only with a match.
        (JoinType::Right, BuildSide::Right) => true,
        _ => false,
    }
}

/// The least and greatest value of one key column, and its distinct values while they are few.
#[derive(Debug)]
struct Column {
    converter: RowConverter,
    low: Option<OwnedRow>,
    high: Option<OwnedRow>,
    values: Option<BTreeSet<OwnedRow>>,
}

/// The least and the greatest value of `array`, a column of whole numbers, as a column of the two; `None` for a
/// column of another type, whose order the row format says, or without a value. The keys of a build side whose
/// values no longer travel were each written in the row format and compared with the bounds, 3.6 ns a build row
/// (025 campaign, profiled pass `e5-all`).
fn ends(array: &ArrayRef) -> Option<ArrayRef> {
    fn of<T: ArrowNumericType>(array: &PrimitiveArray<T>) -> Option<ArrayRef> {
        let two = PrimitiveArray::<T>::from_iter_values([min(array)?, max(array)?]);
        Some(Rc::new(two.with_data_type(array.data_type().clone())))
    }
    downcast_integer_array! {
        array => of(array),
        _ => None,
    }
}

#[cfg(test)]
thread_local! {
    /// The keys this thread's trackers compared one by one with the bounds of their column ([`compared`]).
    static COMPARED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Counts, in the tests, a key compared on its own with the bounds of its column.
#[inline]
fn compared() {
    #[cfg(test)]
    COMPARED.with(|keys| keys.set(keys.get() + 1));
}

/// What a hash join gathers of the keys of its build side for [`KeyBounds`], batch by batch.
#[derive(Debug)]
pub struct BoundsTracker {
    names: Vec<String>,
    columns: Vec<Column>,
    /// The bytes of the keys taken so far, every key column and every row ([`MOST_IN_BYTES`]).
    bytes: usize,
}

impl BoundsTracker {
    /// A tracker of the key columns whose types are `types`, compared with the probe columns named `names`.
    ///
    /// # Errors
    ///
    /// A type the row format does not take.
    pub fn try_new(
        names: Vec<String>,
        types: &[teseladb_columns::datatypes::DataType],
    ) -> Result<Self> {
        if names.len() != types.len() {
            return Err(SqlError::Internal("bounds of keys without their names".into()));
        }
        let columns = types
            .iter()
            .map(|data_type| {
                Ok(Column {
                    converter: RowConverter::new(vec![SortField::new(data_type.clone())])?,
                    low: None,
                    high: None,
                    values: Some(BTreeSet::new()),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Self { names, columns, bytes: 0 })
    }

    /// Takes the key columns `keys` of a batch of the build side, in the order of the tracker's columns.
    ///
    /// # Errors
    ///
    /// A column the row format does not convert.
    pub fn add(&mut self, keys: &[ArrayRef]) -> Result<()> {
        for (column, array) in self.columns.iter_mut().zip(keys) {
            if array.null_count() == array.len() {
                continue;
            }
            // Values too many to travel: of a column of whole numbers only the least and the greatest of the
            // batch can move its bounds.
            let two = match column.values {
                None => ends(array),
                Some(_) => None,
            };
            let array = two.as_ref().unwrap_or(array);
            let rows = column.converter.convert_columns(std::slice::from_ref(array))?;
            for index in (0..array.len()).filter(|&i| array.is_valid(i)) {
                compared();
                let row = rows.row(index);
                self.bytes += row.data().len();
                if column.low.as_ref().is_none_or(|low| row < low.row()) {
                    column.low = Some(row.owned());
                }
                if column.high.as_ref().is_none_or(|high| row > high.row()) {
                    column.high = Some(row.owned());
                }
                if let Some(values) = &mut column.values
                    && !values.iter().any(|v| v.row() == row)
                {
                    if values.len() == MOST_IN_VALUES {
                        column.values = None;
                    } else {
                        values.insert(row.owned());
                    }
                }
            }
        }
        // Keys past the original's size: the values travel no more, the bounds still do.
        if self.bytes > MOST_IN_BYTES {
            for column in &mut self.columns {
                column.values = None;
            }
        }
        Ok(())
    }

    /// The bounds of each key column of what it took.
    ///
    /// # Errors
    ///
    /// A row that does not convert back to its value.
    pub fn bounds(&self) -> Result<Vec<KeyBounds>> {
        self.columns
            .iter()
            .zip(&self.names)
            .map(|(column, name)| {
                let value = |row: &OwnedRow| -> Result<ScalarValue> {
                    let arrays = column.converter.convert_rows([row.row()])?;
                    let array = arrays.first().invariant("a key row")?;
                    ScalarValue::try_from_array(array, 0)
                };
                let values = match &column.values {
                    Some(values) => Some(values.iter().map(value).collect::<Result<Vec<_>>>()?),
                    None => None,
                };
                Ok(KeyBounds {
                    column: name.clone(),
                    low: column.low.as_ref().map(value).transpose()?,
                    high: column.high.as_ref().map(value).transpose()?,
                    values,
                })
            })
            .collect()
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_columns::array::{Int64Array, StringArray};
    use teseladb_columns::datatypes::DataType;

    use super::*;

    #[test]
    fn the_bounds_of_a_build_side_are_its_least_and_greatest_key_without_nulls() -> Result<()> {
        let mut tracker = BoundsTracker::try_new(vec!["k".into()], &[DataType::Int64])?;
        let first: ArrayRef = Rc::new(Int64Array::from(vec![Some(7), None, Some(-3)]));
        let second: ArrayRef = Rc::new(Int64Array::from(vec![Some(12), Some(7)]));
        tracker.add(&[first])?;
        tracker.add(&[second])?;
        let bounds = tracker.bounds()?;
        assert_eq!(
            bounds,
            vec![KeyBounds {
                column: "k".into(),
                low: Some(ScalarValue::Int64(Some(-3))),
                high: Some(ScalarValue::Int64(Some(12))),
                values: Some(vec![
                    ScalarValue::Int64(Some(-3)),
                    ScalarValue::Int64(Some(7)),
                    ScalarValue::Int64(Some(12)),
                ]),
            }]
        );
        Ok(())
    }

    /// Once the values of a key column of whole numbers are too many to travel, its bounds are those of the
    /// least and the greatest value of each batch, found over its numbers: its rows are no longer written in the
    /// row format and compared one by one with the bounds. Compared so, the keys of five million build rows were
    /// 5 % of the CPU of a join with them (025 campaign, profiled pass `e5-all`).
    #[test]
    fn the_bounds_of_many_whole_numbers_come_from_the_least_and_the_greatest_of_each_batch()
    -> Result<()> {
        let key = |n: i64| (n * 7_919) % 100_003 - 50_000;
        let batch = |from: i64| -> ArrayRef {
            Rc::new(Int64Array::from_iter(
                (from..from + 8_192).map(|n| if n % 97 == 0 { None } else { Some(key(n)) }),
            ))
        };
        let mut tracker = BoundsTracker::try_new(vec!["k".into()], &[DataType::Int64])?;
        COMPARED.with(|keys| keys.set(0));
        for from in (0..81_920).step_by(8_192) {
            tracker.add(&[batch(from)])?;
        }
        let compared = COMPARED.with(std::cell::Cell::get);
        let kept = || (0..81_920).filter(|n| n % 97 != 0).map(key);
        let bounds = tracker.bounds()?;
        assert_eq!(bounds[0].low, Some(ScalarValue::Int64(kept().min())));
        assert_eq!(bounds[0].high, Some(ScalarValue::Int64(kept().max())));
        assert_eq!(bounds[0].values, None);
        // The first batch, whose values were still counted, and two keys of each batch after it.
        assert!(compared <= 8_192 + 2 * 9, "{compared} of 81,920 keys compared one by one");
        Ok(())
    }

    #[test]
    fn many_distinct_keys_travel_as_their_bounds_alone() -> Result<()> {
        let mut tracker = BoundsTracker::try_new(vec!["s".into()], &[DataType::Utf8])?;
        let keys: ArrayRef = Rc::new(StringArray::from_iter_values(
            (0..=MOST_IN_VALUES).map(|i| format!("k{i:03}")),
        ));
        tracker.add(&[keys])?;
        let bounds = tracker.bounds()?;
        assert_eq!(bounds[0].values, None);
        assert_eq!(bounds[0].low, Some(ScalarValue::Utf8(Some("k000".into()))));
        assert_eq!(bounds[0].high, Some(ScalarValue::Utf8(Some(format!("k{MOST_IN_VALUES:03}")))));
        Ok(())
    }

    /// The original's limits: at most 150 distinct values, and keys of at most 128 KiB, whichever comes first.
    #[test]
    fn the_values_travel_up_to_150_distinct_keys_and_no_further() -> Result<()> {
        let list = |distinct: i64| -> Result<Option<usize>> {
            let mut tracker = BoundsTracker::try_new(vec!["k".into()], &[DataType::Int64])?;
            // In two batches, each key twice: the distinct ones count.
            let keys: Vec<i64> = (0..distinct).chain(0..distinct).collect();
            let (first, second) = keys.split_at(keys.len() / 2);
            tracker.add(&[Rc::new(Int64Array::from(first.to_vec())) as ArrayRef])?;
            tracker.add(&[Rc::new(Int64Array::from(second.to_vec())) as ArrayRef])?;
            Ok(tracker.bounds()?[0].values.as_ref().map(Vec::len))
        };
        assert_eq!(MOST_IN_VALUES, 150);
        assert_eq!(list(149)?, Some(149));
        assert_eq!(list(150)?, Some(150));
        assert_eq!(list(151)?, None);
        Ok(())
    }

    #[test]
    fn the_values_travel_while_the_keys_weigh_at_most_128_kib() -> Result<()> {
        assert_eq!(MOST_IN_BYTES, 128 * 1024);
        // What one key weighs in the row format.
        let converter = RowConverter::new(vec![SortField::new(DataType::Int64)])?;
        let one: ArrayRef = Rc::new(Int64Array::from(vec![7]));
        let each = converter.convert_columns(&[one])?.row(0).data().len();
        let fit = MOST_IN_BYTES / each;
        // Few distinct keys, many rows: the size decides. A null key weighs nothing.
        let list = |rows: usize| -> Result<Option<Vec<ScalarValue>>> {
            let mut tracker = BoundsTracker::try_new(vec!["k".into()], &[DataType::Int64])?;
            let keys: Vec<Option<i64>> =
                (0..rows).map(|i| i64::try_from(i % 3).ok()).chain([None, None]).collect();
            for chunk in keys.chunks(4_096) {
                tracker.add(&[Rc::new(Int64Array::from(chunk.to_vec())) as ArrayRef])?;
            }
            let bounds = tracker.bounds()?;
            assert_eq!(
                bounds[0].low,
                Some(ScalarValue::Int64(Some(0))),
                "the bounds always travel"
            );
            assert_eq!(bounds[0].high, Some(ScalarValue::Int64(Some(2))));
            Ok(bounds[0].values.clone())
        };
        let three = (0..3).map(|v| ScalarValue::Int64(Some(v))).collect::<Vec<_>>();
        assert_eq!(list(fit)?, Some(three));
        assert_eq!(list(fit + 1)?, None);
        // Two key columns weigh together, as the original weighs every key array of the build side.
        let mut tracker = BoundsTracker::try_new(
            vec!["a".into(), "b".into()],
            &[DataType::Int64, DataType::Int64],
        )?;
        let half: ArrayRef = Rc::new(Int64Array::from(vec![1i64; fit / 2 + 1]));
        tracker.add(&[Rc::clone(&half), half])?;
        assert!(tracker.bounds()?.iter().all(|b| b.values.is_none()));
        Ok(())
    }

    #[test]
    fn a_build_side_of_null_keys_has_no_bounds_and_no_values() -> Result<()> {
        let mut tracker = BoundsTracker::try_new(vec!["k".into()], &[DataType::Int64])?;
        tracker.add(&[Rc::new(Int64Array::from(vec![None, None])) as ArrayRef])?;
        let bounds = tracker.bounds()?;
        assert_eq!((bounds[0].low.clone(), bounds[0].values.clone()), (None, Some(Vec::new())));
        Ok(())
    }

    #[test]
    fn only_the_joins_that_never_give_an_unmatched_probe_row_drop_them() {
        use BuildSide::{Left, Right};
        assert!(drops_unmatched_probe_rows(JoinType::Inner, Right, false, false));
        assert!(drops_unmatched_probe_rows(JoinType::Semi, Right, false, false));
        assert!(drops_unmatched_probe_rows(JoinType::Left, Left, false, false));
        assert!(drops_unmatched_probe_rows(JoinType::Right, Right, false, false));
        assert!(drops_unmatched_probe_rows(JoinType::Anti, Left, false, false));
        assert!(!drops_unmatched_probe_rows(JoinType::Left, Right, false, false));
        assert!(!drops_unmatched_probe_rows(JoinType::Right, Left, false, false));
        assert!(!drops_unmatched_probe_rows(JoinType::Full, Right, false, false));
        assert!(!drops_unmatched_probe_rows(JoinType::Anti, Right, false, false));
        assert!(!drops_unmatched_probe_rows(JoinType::Cross, Right, false, false));
        assert!(!drops_unmatched_probe_rows(JoinType::Inner, Right, true, false));
        assert!(!drops_unmatched_probe_rows(JoinType::Semi, Right, false, true));
    }
}
