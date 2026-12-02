//! Edges of the arrays (025 T043, T212), as the original's arrays answer them: each kind gives back its spare
//! capacity and counts its buffers with and without a null mask, and refuses a null mask of another length or map
//! entries that may be null.

use std::rc::Rc;

use teseladb_columns::array::{
    Array, ArrayRef, BooleanArray, FixedSizeBinaryArray, FixedSizeListArray, Int32Array, ListArray,
    ListViewArray, MapArray, StringArray, StringViewArray, StructArray,
};
use teseladb_columns::buffer::{NullBuffer, OffsetBuffer};
use teseladb_columns::datatypes::{DataType, Field, Fields, Int32Type};

/// Shrinks `array` and checks that it then holds no more than before, with the same values.
fn shrinks<A: Array>(mut array: A) {
    let before = array.get_buffer_memory_size();
    let data = array.to_data();
    array.shrink_to_fit();
    assert!(array.get_buffer_memory_size() <= before);
    assert_eq!(array.to_data(), data);
}

fn entries(nullable_keys: bool) -> StructArray {
    let fields = Fields::from(vec![
        Field::new("keys", DataType::Utf8, nullable_keys),
        Field::new("values", DataType::Int32, true),
    ]);
    StructArray::new(
        fields,
        vec![
            Rc::new(StringArray::from(vec!["a", "b"])) as ArrayRef,
            Rc::new(Int32Array::from(vec![Some(1), None])) as ArrayRef,
        ],
        None,
    )
}

fn map(nulls: Option<NullBuffer>) -> MapArray {
    let entries = entries(false);
    let field = Rc::new(Field::new("entries", entries.data_type().clone(), false));
    MapArray::try_new(field, OffsetBuffer::from_lengths([1, 1]), entries, nulls, false)
        .expect("a map")
}

#[test]
fn every_kind_of_array_shrinks_with_and_without_nulls() {
    shrinks(BooleanArray::from(vec![Some(true), None]));
    shrinks(BooleanArray::from(vec![true]));
    shrinks(StringArray::from(vec![Some("a"), None]));
    shrinks(StringArray::from(vec!["a"]));
    shrinks(StringViewArray::from(vec![Some("a value longer than twelve bytes"), None]));
    shrinks(StringViewArray::from(vec!["a value longer than twelve bytes"]));
    // views whose buffers another array shares keep them as they are
    let shared = StringViewArray::from(vec!["a value longer than twelve bytes"]);
    let other = shared.clone();
    shrinks(shared);
    assert_eq!(other.len(), 1);
    let binaries = |rows: Vec<Option<[u8; 2]>>| {
        FixedSizeBinaryArray::try_from_sparse_iter_with_size(rows.into_iter(), 2).expect("binaries")
    };
    shrinks(binaries(vec![Some([1, 2]), None]));
    shrinks(binaries(vec![Some([1, 2])]));
    shrinks(FixedSizeListArray::from_iter_primitive::<Int32Type, _, _>(
        vec![Some(vec![Some(1)]), None],
        1,
    ));
    shrinks(FixedSizeListArray::from_iter_primitive::<Int32Type, _, _>(
        vec![Some(vec![Some(1)])],
        1,
    ));
    shrinks(ListArray::from_iter_primitive::<Int32Type, _, _>(vec![Some(vec![Some(1)]), None]));
    shrinks(ListArray::from_iter_primitive::<Int32Type, _, _>(vec![Some(vec![Some(1)])]));
    shrinks(ListViewArray::from_iter_primitive::<Int32Type, _, _>(vec![Some(vec![Some(1)]), None]));
    shrinks(ListViewArray::from_iter_primitive::<Int32Type, _, _>(vec![Some(vec![Some(1)])]));
    shrinks(map(None));
    shrinks(map(Some(NullBuffer::from(vec![true, false]))));
    shrinks(entries(false));
    let with_nulls = entries(false);
    let (fields, columns, _) = with_nulls.into_parts();
    shrinks(StructArray::new(fields, columns, Some(NullBuffer::from(vec![true, false]))));
}

#[test]
fn a_null_mask_of_another_length_is_refused() {
    let (fields, columns, _) = entries(false).into_parts();
    let error = StructArray::try_new(fields, columns, Some(NullBuffer::from(vec![true])))
        .expect_err("one null for two rows");
    assert!(error.to_string().contains("Incorrect number of nulls"), "{error}");
    let views = StringViewArray::from(vec!["a", "b"]);
    let (views, buffers, _) = views.into_parts();
    let error =
        StringViewArray::try_new(views, buffers.to_vec(), Some(NullBuffer::from(vec![true])))
            .expect_err("one null for two rows");
    assert!(error.to_string().contains("Incorrect length of null buffer"), "{error}");
}

#[test]
fn map_entries_that_may_be_null_are_refused() {
    let entries = entries(false);
    let nullable = Rc::new(Field::new("entries", entries.data_type().clone(), true));
    let error = MapArray::try_new(nullable, OffsetBuffer::from_lengths([2]), entries, None, false)
        .expect_err("nullable entries");
    assert!(error.to_string().contains("cannot contain nulls"), "{error}");
}
