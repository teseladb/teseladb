//! Bringing several types to one (025 T043, T212), as the original answers it: no types give nothing (an error, not
//! a fault), types of other categories or of no category give nothing, run ends and structs are brought field by
//! field, and binaries meet texts as texts.

use std::rc::Rc;

use teseladb_columns::datatypes::{DataType, Field, Fields};
use teseladb_sqlplan::expr_common::type_coercion::binary::{
    binary_to_string_coercion, try_type_union_resolution, try_type_union_resolution_with_struct,
    type_union_resolution,
};

fn row(field: DataType) -> DataType {
    DataType::Struct(Fields::from(vec![Field::new("a", field, true)]))
}

fn runs(run_ends: DataType, values: DataType) -> DataType {
    DataType::RunEndEncoded(
        Rc::new(Field::new("run_ends", run_ends, false)),
        Rc::new(Field::new("values", values, true)),
    )
}

#[test]
fn no_types_resolve_to_nothing_and_to_an_error_rather_than_a_fault() {
    assert_eq!(type_union_resolution(&[]), None);
    let error = try_type_union_resolution_with_struct(&[]).expect_err("no struct");
    assert!(error.to_string().contains("Expect to get struct"), "{error}");
    assert!(try_type_union_resolution(&[]).is_err());
}

#[test]
fn types_without_a_category_or_with_fields_that_do_not_meet_resolve_to_nothing() {
    assert_eq!(type_union_resolution(&[DataType::Int32, DataType::Binary]), None);
    assert_eq!(type_union_resolution(&[row(DataType::Int32), row(DataType::Boolean)]), None);
    let error =
        try_type_union_resolution_with_struct(&[row(DataType::Int32), row(DataType::Boolean)])
            .expect_err("fields that do not meet");
    assert!(error.to_string().contains("Fail to find the coerced type"), "{error}");
}

#[test]
fn a_field_named_with_a_comma_is_not_two_fields() {
    let one = DataType::Struct(Fields::from(vec![Field::new("a,b", DataType::Int32, true)]));
    let two = DataType::Struct(Fields::from(vec![
        Field::new("a", DataType::Int32, true),
        Field::new("b", DataType::Int32, true),
    ]));
    let error = try_type_union_resolution_with_struct(&[one, two]).expect_err("other keys");
    assert!(error.to_string().contains("mismatched pair a,b and a,b"), "{error}");
}

#[test]
fn run_ends_and_structs_are_brought_to_one_part_by_part() {
    assert_eq!(
        type_union_resolution(&[
            runs(DataType::Int32, DataType::Int32),
            runs(DataType::Int64, DataType::Int64)
        ]),
        Some(runs(DataType::Int64, DataType::Int64))
    );
    assert_eq!(
        try_type_union_resolution_with_struct(&[row(DataType::Int32), row(DataType::Int64)])
            .expect("structs"),
        vec![row(DataType::Int64), row(DataType::Int64)]
    );
}

#[test]
fn binaries_meet_texts_as_texts() {
    use DataType::{BinaryView, LargeUtf8, Utf8, Utf8View};
    assert_eq!(binary_to_string_coercion(&BinaryView, &LargeUtf8), Some(LargeUtf8));
    assert_eq!(binary_to_string_coercion(&Utf8, &BinaryView), Some(Utf8View));
    assert_eq!(binary_to_string_coercion(&LargeUtf8, &BinaryView), Some(LargeUtf8));
}
