//! The row format of the columns: several columns as one run of bytes for each row, whose order as bytes is the
//! order of the values (025 FR-010).

use std::rc::Rc;

use teseladb_columns::array::{
    Array, ArrayRef, BinaryArray, Float64Array, Int32Array, StringArray,
};
use teseladb_columns::row::{RowConverter, SortField};
use teseladb_columns::schema::{DataType, SortOptions};

fn numbers_and_names() -> Vec<ArrayRef> {
    vec![
        Rc::new(Int32Array::from(vec![Some(2), Some(1), None, Some(2), Some(-7)])),
        Rc::new(StringArray::from(vec![Some("b"), Some("z"), Some("a"), Some("ab"), None])),
    ]
}

fn converter(options: [SortOptions; 2]) -> RowConverter {
    let fields = vec![
        SortField::new_with_options(DataType::Int32, options[0]),
        SortField::new_with_options(DataType::Utf8, options[1]),
    ];
    RowConverter::new(fields).expect("the two types have a row format")
}

/// The places of the rows in the order of their bytes.
fn order(converter: &RowConverter, columns: &[ArrayRef]) -> Vec<usize> {
    let rows = converter.convert_columns(columns).expect("columns of the types of the converter");
    let mut places: Vec<usize> = (0..rows.num_rows()).collect();
    places.sort_by(|a, b| rows.row(*a).cmp(&rows.row(*b)));
    places
}

#[test]
fn rows_are_ordered_as_bytes_the_way_their_values_are_ordered() {
    let ascending = converter([SortOptions::default(); 2]);

    // Nulls first, then by the number, and rows of one number by the text.
    assert_eq!(order(&ascending, &numbers_and_names()), vec![2, 4, 1, 3, 0]);
}

#[test]
fn each_column_keeps_its_own_direction_and_its_own_place_for_nulls() {
    let down_and_last = SortOptions { descending: true, nulls_first: false };
    let mixed = converter([down_and_last, SortOptions::default()]);

    // The greatest number first and the null last; the two rows of the number 2 still by their text upwards.
    assert_eq!(order(&mixed, &numbers_and_names()), vec![3, 0, 1, 4, 2]);
}

#[test]
fn rows_give_back_the_columns_they_were_made_from() {
    let columns = numbers_and_names();
    let converter = converter([SortOptions::default(); 2]);

    let rows = converter.convert_columns(&columns).expect("columns of the types of the converter");
    let back = converter.convert_rows(&rows).expect("rows of this converter");

    assert_eq!(back.len(), 2);
    assert_eq!(back[0].as_ref(), columns[0].as_ref());
    assert_eq!(back[1].as_ref(), columns[1].as_ref());
}

#[test]
fn rows_are_added_to_rows_and_one_is_kept_past_them() {
    let converter = converter([SortOptions::default(); 2]);
    let columns = numbers_and_names();
    let mut rows = converter.empty_rows(10, 64);

    converter.append(&mut rows, &columns).expect("columns of the types of the converter");
    converter.append(&mut rows, &columns).expect("columns of the types of the converter");
    let kept = rows.row(1).owned();
    let same = rows.row(6) == kept.row();
    rows.clear();

    assert!(same, "the second row of each batch is the same row");
    assert_eq!(rows.num_rows(), 0);
    assert!(!kept.row().data().is_empty());
}

#[test]
fn rows_travel_as_a_column_of_bytes() {
    let converter = RowConverter::new(vec![SortField::new(DataType::Float64)])
        .expect("a float has a row format");
    let column: ArrayRef =
        Rc::new(Float64Array::from(vec![Some(1.5), None, Some(-0.0), Some(f64::NAN)]));

    let rows = converter.convert_columns(&[Rc::clone(&column)]).expect("a column of floats");
    let bytes: BinaryArray =
        rows.try_into_binary().expect("the rows fit the offsets of a binary column");
    let back =
        converter.convert_rows(&converter.from_binary(bytes)).expect("rows of this converter");

    let floats = back[0].as_any().downcast_ref::<Float64Array>().expect("floats");
    assert_eq!(floats.len(), 4);
    assert_eq!((floats.value(0), floats.is_null(1)), (1.5, true));
    assert!(floats.value(2).is_sign_negative() && floats.value(3).is_nan());
}

#[test]
fn a_converter_says_which_types_have_a_row_format_and_refuses_columns_of_another() {
    let numbers = RowConverter::new(vec![SortField::new(DataType::Int32)])
        .expect("a number has a row format");
    let names: ArrayRef = Rc::new(StringArray::from(vec!["a"]));

    assert!(RowConverter::supports_fields(&[
        SortField::new(DataType::Utf8),
        SortField::new(DataType::Boolean)
    ]));
    assert!(numbers.convert_columns(&[names]).is_err());
    assert!(numbers.convert_columns(&[]).is_err());
}
