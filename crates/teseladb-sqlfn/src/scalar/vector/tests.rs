//! The vector functions (026 FR-050, FR-051, contracts/sql-vector.md): a constant against a constant, a column against
//! a constant, a column against a column; NULL for a NULL argument and, in `vec_cosine_distance`, for a vector of norm
//! zero; `EmbeddingDimensionMismatch` for two vectors of different dimensions, in the row where they differ.

use std::rc::Rc;

use teseladb_columns::array::{
    Array, ArrayRef, AsArray, FixedSizeListArray, Float32Array, Int64Array, ListArray,
};
use teseladb_columns::buffer::{NullBuffer, OffsetBuffer, ScalarBuffer};
use teseladb_columns::datatypes::{DataType, Field, Float64Type, Int32Type};
use teseladb_sqlplan::common::config::ConfigOptions;
use teseladb_sqlplan::common::{Result, ScalarValue, SqlError};
use teseladb_sqlplan::expr::{ColumnarValue, ScalarFunctionArgs, ScalarUDF};

use super::*;
use crate::coded::CodedError;

/// A column of `VECTOR(width)` with these rows.
fn fixed(width: i32, rows: &[Option<&[f32]>]) -> ArrayRef {
    let mut values = Vec::new();
    for row in rows {
        match row {
            Some(row) => values.extend_from_slice(row),
            None => values.resize(values.len() + width as usize, 0.0),
        }
    }
    let nulls = NullBuffer::from(rows.iter().map(Option::is_some).collect::<Vec<_>>());
    let values = Rc::new(Float32Array::from(values));
    Rc::new(FixedSizeListArray::new(vector_element(), width, values, Some(nulls)))
}

/// A column of lists of `values` (Float32 for `VECTOR`, Int64 for an array of numbers) with these row lengths.
fn listed(values: ArrayRef, lengths: &[Option<usize>]) -> ArrayRef {
    let element = Rc::new(Field::new_list_field(values.data_type().clone(), true));
    let mut offsets = vec![0_i32];
    for length in lengths {
        offsets.push(offsets[offsets.len() - 1] + length.unwrap_or(0) as i32);
    }
    let nulls = NullBuffer::from(lengths.iter().map(Option::is_some).collect::<Vec<_>>());
    let offsets = OffsetBuffer::new(ScalarBuffer::from(offsets));
    Rc::new(ListArray::new(element, offsets, values, Some(nulls)))
}

/// A constant vector.
fn constant(components: &[f32]) -> ColumnarValue {
    let array = fixed(components.len() as i32, &[Some(components)]);
    ColumnarValue::Scalar(ScalarValue::try_from_array(array.as_ref(), 0).expect("a constant"))
}

/// `function` on `args` over `rows` rows.
fn call(function: &ScalarUDF, args: Vec<ColumnarValue>, rows: usize) -> Result<ColumnarValue> {
    let types: Vec<DataType> = args.iter().map(ColumnarValue::data_type).collect();
    let arg_fields = types.iter().map(|t| Rc::new(Field::new("a", t.clone(), true))).collect();
    let return_type = function.return_type(&types)?;
    function.invoke_with_args(ScalarFunctionArgs {
        args,
        arg_fields,
        number_rows: rows,
        return_field: Rc::new(Field::new("f", return_type, true)),
        config_options: Rc::new(ConfigOptions::default()),
    })
}

/// The Float64 results of `value` over `rows` rows.
fn doubles(value: ColumnarValue, rows: usize) -> Vec<Option<f64>> {
    let array = value.into_array(rows).expect("an array");
    array.as_primitive::<Float64Type>().iter().collect()
}

/// The code of an error the function raised.
fn code(error: &SqlError) -> Option<i32> {
    match error {
        SqlError::External(inner) => inner.downcast_ref::<CodedError>().map(|c| c.code),
        SqlError::Context(_, inner) => code(inner),
        _ => None,
    }
}

#[test]
fn each_function_of_two_constants() {
    let one = |f: Rc<ScalarUDF>, a: &[f32], b: &[f32]| {
        doubles(call(&f, vec![constant(a), constant(b)], 1).expect("a value"), 1)[0]
    };
    assert_eq!(one(vec_cosine_distance(), &[1.0, 0.0], &[0.0, 1.0]), Some(1.0));
    assert_eq!(one(vec_cosine_distance(), &[1.0, 2.0], &[2.0, 4.0]), Some(0.0));
    assert_eq!(one(vec_l2_distance(), &[1.0, 1.0], &[4.0, 5.0]), Some(5.0));
    assert_eq!(one(vec_inner_product(), &[2.0, 3.0], &[4.0, -1.0]), Some(5.0));
    let norm = call(&vec_norm(), vec![constant(&[3.0, 4.0])], 1).expect("a norm");
    assert_eq!(doubles(norm, 1), [Some(5.0)]);
    let dims = call(&vec_dims(), vec![constant(&[3.0, 4.0, 5.0])], 1).expect("dimensions");
    let dims = dims.into_array(1).expect("an array");
    assert_eq!(dims.as_primitive::<Int32Type>().value(0), 3);
}

#[test]
fn a_null_argument_gives_null() {
    let null =
        ColumnarValue::Scalar(ScalarValue::try_from(&vector_type(2)).expect("a null vector"));
    for function in [vec_cosine_distance(), vec_l2_distance(), vec_inner_product()] {
        let value = call(&function, vec![constant(&[1.0, 2.0]), null.clone()], 1).expect("a value");
        assert_eq!(doubles(value, 1), [None], "{}", function.name());
    }
    assert_eq!(doubles(call(&vec_norm(), vec![null.clone()], 1).expect("a norm"), 1), [None]);
    let dims =
        call(&vec_dims(), vec![null], 1).expect("dimensions").into_array(1).expect("an array");
    assert!(dims.is_null(0));
    // A row that is NULL in a column, and a vector with a NULL component.
    let column = fixed(2, &[Some(&[3.0, 4.0]), None]);
    let norms = call(&vec_norm(), vec![ColumnarValue::Array(column)], 2).expect("norms");
    assert_eq!(doubles(norms, 2), [Some(5.0), None]);
    let with_null = listed(Rc::new(Int64Array::from(vec![Some(3), None])), &[Some(2)]);
    let norms = call(&vec_norm(), vec![ColumnarValue::Array(with_null)], 1).expect("norms");
    assert_eq!(doubles(norms, 1), [None]);
}

#[test]
fn the_cosine_distance_of_a_vector_of_norm_zero_is_null() {
    let value = call(&vec_cosine_distance(), vec![constant(&[0.0, 0.0]), constant(&[1.0, 2.0])], 1);
    assert_eq!(doubles(value.expect("a value"), 1), [None]);
    // The other distances have a value.
    let value = call(&vec_l2_distance(), vec![constant(&[0.0, 0.0]), constant(&[3.0, 4.0])], 1);
    assert_eq!(doubles(value.expect("a value"), 1), [Some(5.0)]);
}

#[test]
fn a_column_against_a_constant_and_against_a_column() {
    let column = fixed(2, &[Some(&[1.0, 1.0]), Some(&[4.0, 5.0]), None, Some(&[1.0, 2.0])]);
    let against_constant = call(
        &vec_l2_distance(),
        vec![ColumnarValue::Array(Rc::clone(&column)), constant(&[1.0, 1.0])],
        4,
    );
    assert_eq!(
        doubles(against_constant.expect("distances"), 4),
        [Some(0.0), Some(5.0), None, Some(1.0)]
    );
    let other =
        fixed(2, &[Some(&[2.0, 2.0]), Some(&[1.0, 1.0]), Some(&[1.0, 1.0]), Some(&[1.0, 2.0])]);
    let products = call(
        &vec_inner_product(),
        vec![ColumnarValue::Array(column), ColumnarValue::Array(other)],
        4,
    );
    assert_eq!(doubles(products.expect("products"), 4), [Some(4.0), Some(9.0), None, Some(5.0)]);
}

#[test]
fn vectors_of_different_dimensions_fail_with_embedding_dimension_mismatch() {
    for function in [vec_cosine_distance(), vec_l2_distance(), vec_inner_product()] {
        let error = call(&function, vec![constant(&[1.0, 2.0]), constant(&[1.0, 2.0, 3.0])], 1)
            .expect_err("two dimensions and three");
        assert_eq!(code(&error), Some(EMBEDDING_DIMENSION_MISMATCH), "{error}");
        assert!(error.to_string().contains("EmbeddingDimensionMismatch"), "{error}");
    }
}

#[test]
fn a_vector_column_without_dimensions_fails_at_the_row_that_does_not_match() {
    // `VECTOR`: rows of two, two and three components against a constant of two.
    let values = Rc::new(Float32Array::from(vec![1.0, 1.0, 4.0, 5.0, 1.0, 2.0, 3.0]));
    let column = listed(values, &[Some(2), Some(2), Some(3)]);
    let first_two = column.slice(0, 2);
    let fine =
        call(&vec_l2_distance(), vec![ColumnarValue::Array(first_two), constant(&[1.0, 1.0])], 2);
    assert_eq!(doubles(fine.expect("distances"), 2), [Some(0.0), Some(5.0)]);
    let error =
        call(&vec_l2_distance(), vec![ColumnarValue::Array(column), constant(&[1.0, 1.0])], 3)
            .expect_err("the third row has three components");
    assert_eq!(code(&error), Some(EMBEDDING_DIMENSION_MISMATCH));
    assert!(error.to_string().contains("3 and 2"), "{error}");
    // `vec_dims` gives each row's length.
    let values = Rc::new(Float32Array::from(vec![1.0, 1.0, 4.0, 5.0, 1.0, 2.0, 3.0]));
    let column = listed(values, &[Some(2), Some(2), Some(3)]);
    let dims = call(&vec_dims(), vec![ColumnarValue::Array(column)], 3).expect("dimensions");
    let dims = dims.into_array(3).expect("an array");
    assert_eq!(dims.as_primitive::<Int32Type>().values().to_vec(), [2, 2, 3]);
}

#[test]
fn arrays_of_numbers_of_different_lengths_fail_column_against_column() {
    let left = listed(Rc::new(Int64Array::from(vec![1, 2, 3, 4, 5])), &[Some(2), Some(3)]);
    let right = listed(Rc::new(Int64Array::from(vec![1, 2, 3, 4])), &[Some(2), Some(2)]);
    let error = call(
        &vec_inner_product(),
        vec![ColumnarValue::Array(left.slice(0, 2)), ColumnarValue::Array(right.slice(0, 2))],
        2,
    )
    .expect_err("three components and two");
    assert_eq!(code(&error), Some(EMBEDDING_DIMENSION_MISMATCH));
    let products = call(
        &vec_inner_product(),
        vec![ColumnarValue::Array(left.slice(0, 1)), ColumnarValue::Array(right.slice(0, 1))],
        1,
    );
    assert_eq!(doubles(products.expect("a product"), 1), [Some(5.0)]);
}

#[test]
fn an_argument_that_is_not_a_vector_is_refused_when_planned() {
    assert!(vec_l2_distance().return_type(&[DataType::Utf8, vector_type(2)]).is_err());
    assert!(vec_norm().return_type(&[DataType::Int64]).is_err());
    let numbers = DataType::new_list(DataType::Int64, true);
    assert_eq!(vec_norm().return_type(&[numbers]).ok(), Some(DataType::Float64));
    assert_eq!(vec_dims().return_type(&[vector_type(4)]).ok(), Some(DataType::Int32));
}

fn planned(name: &[&str], modifiers: &[&str]) -> Result<Option<DataType>> {
    use teseladb_sqlparse::ast::{Ident, ObjectName};
    let name = ObjectName::from(name.iter().map(|part| Ident::new(*part)).collect::<Vec<_>>());
    let sql_type = SqlType::Custom(name, modifiers.iter().map(|m| m.to_string()).collect());
    Ok(VectorTypePlanner.plan_type_field(&sql_type)?.map(|field| field.data_type().clone()))
}

#[test]
fn vector_types_are_planned_in_any_case_with_positive_dimensions() {
    assert_eq!(planned(&["vector"], &[" 3 "]).ok(), Some(Some(vector_type(3))));
    assert_eq!(planned(&["Vector"], &[]).ok(), Some(Some(variable_vector_type())));
    // Other types are left to the planner.
    assert_eq!(planned(&["point"], &["3"]).ok(), Some(None));
    assert_eq!(planned(&["s", "vector"], &["3"]).ok(), Some(None));
    assert_eq!(VectorTypePlanner.plan_type_field(&SqlType::Int(None)).ok(), Some(None));
    for dimensions in ["0", "-2", "three"] {
        let error = planned(&["VECTOR"], &[dimensions]).expect_err(dimensions).to_string();
        assert!(error.contains(&format!("a positive number, not {dimensions}")), "{error}");
    }
    let error = planned(&["VECTOR"], &["2", "3"]).expect_err("two modifiers").to_string();
    assert!(error.contains("VECTOR takes one number of dimensions"), "{error}");
}

#[test]
fn only_lists_of_float32_are_vectors() {
    assert_eq!(vector_dimensions(&vector_type(5)), Some(Some(5)));
    assert_eq!(vector_dimensions(&variable_vector_type()), Some(None));
    let doubles =
        DataType::FixedSizeList(Rc::new(Field::new_list_field(DataType::Float64, true)), 5);
    assert_eq!(vector_dimensions(&doubles), None);
    assert_eq!(vector_dimensions(&DataType::new_list(DataType::Float64, true)), None);
}
