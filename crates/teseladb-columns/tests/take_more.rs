//! Taking rows by index (025 T043, T212): a checked take refuses an index past the end, indices whose type cannot
//! count to the length of the values need no check, values of sixteen bytes are taken whole, and a batch is taken
//! column by column — as the original's take kernels answer.

use std::rc::Rc;

use teseladb_columns::array::{
    Array, ArrayRef, FixedSizeBinaryArray, Int8Array, Int32Array, Int64Array, RecordBatch,
    StringArray,
};
use teseladb_columns::compute::select::take::{TakeOptions, take, take_record_batch};
use teseladb_columns::datatypes::{DataType, Field, Schema};

#[test]
fn a_checked_take_refuses_an_index_past_the_end() {
    let values = Int32Array::from(vec![1, 2, 3]);
    let checked = Some(TakeOptions { check_bounds: true });
    let inside = Int64Array::from(vec![2, 0]);
    let taken = take(&values, &inside, checked.clone()).expect("in range");
    assert_eq!(taken.as_any().downcast_ref::<Int32Array>().expect("ints").values(), &[3, 1]);
    let outside = Int64Array::from(vec![0, 3]);
    assert!(take(&values, &outside, checked.clone()).is_err());
    // Indices of eight bits cannot reach past 300 values: there is nothing to check.
    let many = Int32Array::from((0..300).collect::<Vec<_>>());
    let small = Int8Array::from(vec![5, 7]);
    let taken = take(&many, &small, checked).expect("in range");
    assert_eq!(taken.len(), 2);
}

#[test]
fn values_of_sixteen_bytes_are_taken_whole() {
    let rows: Vec<Option<[u8; 16]>> = vec![Some([1; 16]), None, Some([3; 16])];
    let values = FixedSizeBinaryArray::try_from_sparse_iter_with_size(rows.into_iter(), 16)
        .expect("sixteen bytes");
    let taken = take(&values, &Int32Array::from(vec![Some(2), None, Some(1), Some(0)]), None)
        .expect("taken");
    let taken = taken.as_any().downcast_ref::<FixedSizeBinaryArray>().expect("bytes");
    assert_eq!(taken.value(0), &[3; 16]);
    assert!(taken.is_null(1) && taken.is_null(2));
    assert_eq!(taken.value(3), &[1; 16]);
}

#[test]
fn a_batch_is_taken_column_by_column_and_refuses_rows_it_has_not() {
    let schema = Rc::new(Schema::new(vec![
        Field::new("a", DataType::Int32, false),
        Field::new("b", DataType::Utf8, true),
    ]));
    let batch = RecordBatch::try_new(
        schema,
        vec![
            Rc::new(Int32Array::from(vec![1, 2, 3])) as ArrayRef,
            Rc::new(StringArray::from(vec![Some("x"), None, Some("z")])),
        ],
    )
    .expect("a batch");
    let taken = take_record_batch(&batch, &Int64Array::from(vec![2, 2, 0])).expect("taken");
    assert_eq!(taken.num_rows(), 3);
    let b = taken.column(1).as_any().downcast_ref::<StringArray>().expect("texts");
    assert_eq!((b.value(0), b.value(2)), ("z", "x"));
    assert!(take_record_batch(&batch, &Int64Array::from(vec![5])).is_err());
    assert!(take_record_batch(&batch, &StringArray::from(vec!["0"])).is_err());
}
