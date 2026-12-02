//! Edges of the selection kernels and of the text of floats (025 T043, T212), as the original's kernels answer
//! them: a filter longer than its array and an index out of bounds are refused, indices of a narrow type take from
//! a longer array, no indices interleave nothing, and a negative zero of single precision is written with its sign.

use std::rc::Rc;

use teseladb_columns::array::{
    Array, BooleanArray, Float32Array, Int8Array, Int32Array, ListArray, ListViewArray, StringArray,
};
use teseladb_columns::compute::{TakeOptions, cast, filter, interleave, take};
use teseladb_columns::datatypes::{DataType, Field, Int32Type};

#[test]
fn a_filter_longer_than_its_array_is_refused() {
    let error = filter(&Int32Array::from(vec![1]), &BooleanArray::from(vec![true, false]))
        .expect_err("a longer filter");
    assert!(error.to_string().contains("larger than target array"), "{error}");
}

#[test]
fn checked_indices_out_of_bounds_are_refused_and_narrow_ones_take_from_longer_arrays() {
    let checked = Some(TakeOptions { check_bounds: true });
    let values = Int32Array::from(vec![1, 2]);
    for index in [5, -1] {
        let error = take(&values, &Int32Array::from(vec![index]), checked.clone())
            .expect_err("out of bounds");
        assert!(error.to_string().contains("out of bounds"), "{error}");
    }
    let long = Int32Array::from((0..300).collect::<Vec<_>>());
    let taken = take(&long, &Int8Array::from(vec![7]), checked).expect("an index in bounds");
    assert_eq!(taken.as_ref(), &Int32Array::from(vec![7]) as &dyn Array);
}

#[test]
fn no_indices_interleave_nothing() {
    let values = StringArray::from(vec!["a"]);
    let interleaved = interleave(&[&values as &dyn Array], &[]).expect("no rows");
    assert_eq!(interleaved.len(), 0);
    assert_eq!(interleaved.data_type(), &DataType::Utf8);
}

#[test]
fn a_list_view_of_empty_rows_is_cast_to_a_list_of_empty_rows() {
    let views = ListViewArray::from_iter_primitive::<Int32Type, _, _>(vec![
        Some(Vec::<Option<i32>>::new()),
        None,
    ]);
    let item = Rc::new(Field::new_list_field(DataType::Int32, true));
    let lists = cast(&views, &DataType::List(item)).expect("a list");
    let expected = ListArray::from_iter_primitive::<Int32Type, _, _>(vec![
        Some(Vec::<Option<i32>>::new()),
        None,
    ]);
    assert_eq!(lists.as_ref(), &expected as &dyn Array);
}

#[test]
fn a_negative_zero_of_single_precision_keeps_its_sign_as_text() {
    let text = cast(&Float32Array::from(vec![-0.0_f32, 0.0]), &DataType::Utf8).expect("texts");
    assert_eq!(text.as_ref(), &StringArray::from(vec!["-0.0", "0.0"]) as &dyn Array);
}
