//! The scalar functions over every kind of value they take (025 FR-012): each case gives the value of the original
//! or its error.

use std::rc::Rc;

use teseladb_columns::array::{Array, ArrayRef};
use teseladb_columns::datatypes::{DataType, Field};
use teseladb_sqlplan::common::config::ConfigOptions;
use teseladb_sqlplan::common::{Result, ScalarValue};
use teseladb_sqlplan::expr::{ColumnarValue, ReturnFieldArgs, ScalarFunctionArgs, ScalarUDF};

mod arrays;
mod codes;
mod datetime;
mod joined;
mod math;
mod nested;
mod positions;
mod regex;
mod strings;

/// Calls `function` on `args` over `rows` rows; the result as an array.
pub fn call(function: &ScalarUDF, args: Vec<ColumnarValue>, rows: usize) -> Result<ArrayRef> {
    invoke(function, args, rows)?.into_array(rows)
}

/// Calls `function` on `args` over `rows` rows, as the executor does.
pub fn invoke(
    function: &ScalarUDF,
    args: Vec<ColumnarValue>,
    rows: usize,
) -> Result<ColumnarValue> {
    let arg_fields: Vec<_> = args
        .iter()
        .enumerate()
        .map(|(index, arg)| Rc::new(Field::new(format!("a{index}"), arg.data_type(), true)))
        .collect();
    let scalars: Vec<Option<&ScalarValue>> = args
        .iter()
        .map(|arg| match arg {
            ColumnarValue::Scalar(value) => Some(value),
            ColumnarValue::Array(_) => None,
        })
        .collect();
    let return_field = function.return_field_from_args(ReturnFieldArgs {
        arg_fields: &arg_fields,
        scalar_arguments: &scalars,
    })?;
    function.invoke_with_args(ScalarFunctionArgs {
        args,
        arg_fields,
        number_rows: rows,
        return_field,
        config_options: Rc::new(ConfigOptions::default()),
    })
}

/// The rows of `array` as scalars.
pub fn rows(array: &ArrayRef) -> Vec<ScalarValue> {
    (0..array.len())
        .map(|index| ScalarValue::try_from_array(array.as_ref(), index).expect("a row"))
        .collect()
}

/// A scalar argument.
pub fn scalar(value: ScalarValue) -> ColumnarValue {
    ColumnarValue::Scalar(value)
}

/// An array argument made of `values`, all of one type.
pub fn array(values: Vec<ScalarValue>) -> ColumnarValue {
    ColumnarValue::Array(ScalarValue::iter_to_array(values).expect("values of one type"))
}

/// Texts of `kind` (`Utf8`, `LargeUtf8` or `Utf8View`), a `None` being a null.
pub fn texts(kind: &DataType, values: &[Option<&str>]) -> Vec<ScalarValue> {
    values
        .iter()
        .map(|value| {
            ScalarValue::Utf8(value.map(str::to_string)).cast_to(kind).expect("a text of the type")
        })
        .collect()
}

/// The three kinds of text.
pub const TEXT_KINDS: [DataType; 3] = [DataType::Utf8, DataType::LargeUtf8, DataType::Utf8View];

/// Asserts that `result` failed with a message that contains `text`.
pub fn assert_error<T: std::fmt::Debug>(result: Result<T>, text: &str) {
    let error = result.expect_err(text);
    assert!(error.to_string().contains(text), "{error} does not say {text}");
}
