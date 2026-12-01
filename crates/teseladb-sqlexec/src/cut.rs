//! Where an operator cuts its work within a batch: as many rows as its budget pays for, and at least one.

use teseladb_columns::array::{Array, AsArray};
use teseladb_columns::datatypes::DataType;
use teseladb_columns::record_batch::RecordBatch;

use crate::aggregate::weigh::value_bytes;
use crate::budget::Budget;

/// The bytes of the rows `[from, to)` of `column`: exact for strings and binaries, the width of a value for fixed
/// width types, the values of those rows for nested types and the average of the column for the rest.
fn column_bytes(column: &dyn Array, from: usize, to: usize) -> usize {
    let rows = to - from;
    match column.data_type() {
        DataType::Utf8 => {
            let offsets = column.as_string::<i32>().value_offsets();
            (offsets[to] - offsets[from]) as usize
        }
        DataType::LargeUtf8 => {
            let offsets = column.as_string::<i64>().value_offsets();
            (offsets[to] - offsets[from]) as usize
        }
        DataType::Binary => {
            let offsets = column.as_binary::<i32>().value_offsets();
            (offsets[to] - offsets[from]) as usize
        }
        DataType::LargeBinary => {
            let offsets = column.as_binary::<i64>().value_offsets();
            (offsets[to] - offsets[from]) as usize
        }
        DataType::Utf8View => {
            let views = column.as_string_view();
            (from..to).map(|i| views.views()[i] as u32 as usize).sum()
        }
        DataType::BinaryView => {
            let views = column.as_binary_view();
            (from..to).map(|i| views.views()[i] as u32 as usize).sum()
        }
        DataType::Null => 0,
        DataType::Boolean => rows.div_ceil(8),
        other => match other.primitive_width() {
            Some(width) => width * rows,
            // A nested column of a slice keeps the buffers (and a list its whole child) of the batch it was cut
            // from: its values are counted value by value over the rows asked for.
            None if other.is_nested() => value_bytes(column.slice(from, rows).as_ref()),
            None if column.is_empty() => 0,
            None => column.get_array_memory_size() * rows / column.len(),
        },
    }
}

/// The bytes of the rows `[from, to)` of `batch`.
pub fn rows_bytes(batch: &RecordBatch, from: usize, to: usize) -> usize {
    batch.columns().iter().map(|column| column_bytes(column.as_ref(), from, to)).sum()
}

/// How many rows from `from` the remaining budget pays for, never past the end of the batch. A step that spent
/// nothing yet takes at least one row, so it always advances; a step that already worked takes none when the next
/// row costs more than what remains, and the operator yields.
pub fn rows_within(batch: &RecordBatch, from: usize, budget: &Budget) -> usize {
    let left = batch.num_rows() - from;
    if left == 0 {
        return 0;
    }
    let remaining = budget.remaining();
    if budget.spent() > 0 && Budget::cost(1, rows_bytes(batch, from, from + 1)) > remaining {
        return 0;
    }
    if Budget::cost(left, rows_bytes(batch, from, batch.num_rows())) <= remaining {
        return left;
    }
    // The largest count whose cost fits, by halving: the cost grows with the count.
    let (mut fits, mut over) = (0usize, left);
    while over - fits > 1 {
        let mid = fits + (over - fits) / 2;
        if Budget::cost(mid, rows_bytes(batch, from, from + mid)) <= remaining {
            fits = mid;
        } else {
            over = mid;
        }
    }
    fits.max(1)
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use std::rc::Rc;

    use teseladb_columns::array::{ArrayRef, Int64Array, ListArray, StringArray};
    use teseladb_columns::datatypes::Int64Type;

    use super::*;

    fn batch() -> RecordBatch {
        let numbers: ArrayRef = Rc::new(Int64Array::from(vec![1, 2, 3, 4]));
        let long = "x".repeat(6400);
        let words: ArrayRef = Rc::new(StringArray::from(vec!["a", long.as_str(), "b", "c"]));
        RecordBatch::try_from_iter([("n", numbers), ("w", words)]).expect("a batch")
    }

    #[test]
    fn the_bytes_of_rows_count_each_string_exactly() {
        let batch = batch();
        assert_eq!(rows_bytes(&batch, 0, 1), 8 + 1);
        assert_eq!(rows_bytes(&batch, 1, 2), 8 + 6400);
    }

    #[test]
    fn a_row_of_lists_cut_from_a_batch_weighs_what_the_same_row_built_alone_weighs() {
        let lists = |rows: Vec<Option<Vec<Option<i64>>>>| -> RecordBatch {
            let column: ArrayRef = Rc::new(ListArray::from_iter_primitive::<Int64Type, _, _>(rows));
            RecordBatch::try_from_iter([("l", column)]).expect("a batch")
        };
        let long: Vec<Option<i64>> = (0..1_000).map(Some).collect();
        let batch = lists(vec![
            Some(long.clone()),
            Some(vec![Some(1)]),
            Some(long),
            Some(vec![Some(2), Some(3)]),
        ]);
        let alone = lists(vec![Some(vec![Some(2), Some(3)])]);

        let cut = batch.slice(3, 1);
        assert_eq!(rows_bytes(&alone, 0, 1), 4 + 2 * 8);
        assert_eq!(rows_bytes(&cut, 0, 1), rows_bytes(&alone, 0, 1));
        assert_eq!(rows_bytes(&batch, 3, 4), rows_bytes(&alone, 0, 1));
    }

    #[test]
    fn a_budget_takes_the_rows_it_pays_for_and_at_least_one() {
        let batch = batch();
        assert_eq!(rows_within(&batch, 0, &Budget::unlimited()), 4);
        assert_eq!(rows_within(&batch, 0, &Budget::new(1)), 1);
        // The first row costs one unit; the second, with its long string, a hundred more.
        assert_eq!(rows_within(&batch, 0, &Budget::new(50)), 1);
        assert_eq!(rows_within(&batch, 1, &Budget::new(1)), 1);
        assert_eq!(rows_within(&batch, 2, &Budget::new(2)), 2);
        assert_eq!(rows_within(&batch, 4, &Budget::new(2)), 0);
    }
}
