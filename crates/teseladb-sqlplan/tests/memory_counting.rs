//! The memory of columns of every kind, counted once per buffer (025 T043, T212): a buffer two columns share is
//! counted once, and a tracker that takes back what it counted ends at nothing — as the original counts batches.

use std::rc::Rc;

use teseladb_columns::array::{
    Array, ArrayRef, DictionaryArray, FixedSizeListArray, Int32Array, LargeListArray,
    LargeListViewArray, ListViewArray, NullArray, RecordBatch, RunArray, StringArray, UnionArray,
};
use teseladb_columns::buffer::ScalarBuffer;
use teseladb_columns::compute::cast;
use teseladb_columns::datatypes::{
    ArrowDictionaryKeyType, DataType, Field, Int8Type, Int16Type, Int32Type, Int64Type, Schema,
    UInt8Type, UInt16Type, UInt32Type, UInt64Type, UnionFields,
};
use teseladb_sqlplan::common::utils::memory::{RecordBatchMemoryCounter, RecordBatchMemoryTracker};

fn dict<K: ArrowDictionaryKeyType>() -> ArrayRef {
    let texts = StringArray::from(vec!["a", "b", "a"]);
    let target = DataType::Dictionary(Box::new(K::DATA_TYPE), Box::new(DataType::Utf8));
    let array = cast(&texts, &target).expect("a dictionary");
    assert!(array.as_any().downcast_ref::<DictionaryArray<K>>().is_some());
    array
}

fn columns() -> Vec<ArrayRef> {
    let ints = || Some(vec![Some(1), None, Some(3)]);
    let runs16: RunArray<Int16Type> = vec!["a", "a", "b"].into_iter().collect();
    let runs64: RunArray<Int64Type> = vec!["a", "b", "b"].into_iter().collect();
    let union = UnionArray::try_new(
        UnionFields::try_new(vec![0], vec![Field::new("a", DataType::Int32, true)])
            .expect("fields"),
        ScalarBuffer::from(vec![0_i8, 0, 0]),
        None,
        vec![Rc::new(Int32Array::from(vec![1, 2, 3])) as ArrayRef],
    )
    .expect("a union");
    vec![
        Rc::new(LargeListArray::from_iter_primitive::<Int32Type, _, _>(vec![ints(), None, ints()])),
        Rc::new(ListViewArray::from_iter_primitive::<Int32Type, _, _>(vec![ints(), None, ints()])),
        Rc::new(LargeListViewArray::from_iter_primitive::<Int32Type, _, _>(vec![
            ints(),
            None,
            ints(),
        ])),
        Rc::new(FixedSizeListArray::from_iter_primitive::<Int32Type, _, _>(
            vec![ints(), None, ints()],
            3,
        )),
        dict::<Int8Type>(),
        dict::<Int16Type>(),
        dict::<Int64Type>(),
        dict::<UInt8Type>(),
        dict::<UInt16Type>(),
        dict::<UInt32Type>(),
        dict::<UInt64Type>(),
        Rc::new(runs16),
        Rc::new(runs64),
        Rc::new(union),
        Rc::new(NullArray::new(3)),
    ]
}

#[test]
fn a_tracker_counts_each_kind_of_column_and_gives_it_all_back() {
    for column in columns() {
        let mut tracker = RecordBatchMemoryTracker::new();
        let counted = tracker.count_array(column.as_ref());
        assert_eq!(tracker.memory_usage(), counted, "{}", column.data_type());
        // The same buffers counted again add nothing.
        assert_eq!(tracker.count_array(column.as_ref()), 0, "{}", column.data_type());
        tracker.uncount_array(column.as_ref());
        tracker.uncount_array(column.as_ref());
        assert_eq!(tracker.memory_usage(), 0, "{}", column.data_type());

        let mut counter = RecordBatchMemoryCounter::new();
        assert_eq!(counter.count_array(column.as_ref()), counted, "{}", column.data_type());
    }
}

#[test]
fn a_batch_of_every_kind_is_counted_with_its_arrays_and_given_back() {
    let columns = columns();
    let fields: Vec<Field> = columns
        .iter()
        .enumerate()
        .map(|(i, c)| Field::new(format!("c{i}"), c.data_type().clone(), true))
        .collect();
    let batch = RecordBatch::try_new(Rc::new(Schema::new(fields)), columns).expect("a batch");
    let mut tracker = RecordBatchMemoryTracker::new();
    let with_overhead = tracker.count_batch_with_array_overhead(&batch);
    assert!(with_overhead > 0);
    tracker.uncount_batch_with_array_overhead(&batch);
    assert_eq!(tracker.memory_usage(), 0);
    let mut counter = RecordBatchMemoryCounter::new();
    assert_eq!(counter.count_batch_with_array_overhead(&batch), with_overhead);
}
