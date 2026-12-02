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
mod refusals;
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

#[test]
fn arrow_metadata_gives_the_metadata_of_its_argument_whole_or_by_key() -> Result<()> {
    use std::collections::BTreeMap;
    let function = teseladb_sqlfn::scalar::core::arrow_metadata();
    let field = Rc::new(
        Field::new("a0", DataType::Int32, true)
            .with_metadata(BTreeMap::from([("unit".to_string(), "m".to_string())])),
    );
    let run = |args: Vec<ColumnarValue>| -> Result<ColumnarValue> {
        let mut arg_fields = vec![Rc::clone(&field)];
        let mut scalars: Vec<Option<&ScalarValue>> = vec![None];
        if let Some(ColumnarValue::Scalar(key)) = args.get(1) {
            arg_fields.push(Rc::new(Field::new("a1", DataType::Utf8, true)));
            scalars.push(Some(key));
        }
        let return_field = function.return_field_from_args(ReturnFieldArgs {
            arg_fields: &arg_fields,
            scalar_arguments: &scalars,
        })?;
        function.invoke_with_args(ScalarFunctionArgs {
            args: args.clone(),
            arg_fields,
            number_rows: 1,
            return_field,
            config_options: Rc::new(ConfigOptions::default()),
        })
    };
    let value = scalar(ScalarValue::Int32(Some(1)));
    let by_key = run(vec![value.clone(), scalar(ScalarValue::Utf8(Some("unit".into())))])?;
    assert!(matches!(by_key, ColumnarValue::Scalar(ScalarValue::Utf8(Some(ref v))) if v == "m"));
    let missing = run(vec![value.clone(), scalar(ScalarValue::Utf8(Some("other".into())))])?;
    assert!(matches!(missing, ColumnarValue::Scalar(ScalarValue::Utf8(None))));
    let whole = run(vec![value])?;
    assert!(matches!(whole, ColumnarValue::Scalar(ScalarValue::Map(_))));
    Ok(())
}

#[test]
fn union_extract_takes_the_values_of_one_member_and_refuses_what_is_not_a_union_or_a_name()
-> Result<()> {
    use teseladb_columns::array::{Int32Array, StringArray, UnionArray};
    use teseladb_columns::buffer::ScalarBuffer;
    use teseladb_columns::datatypes::UnionFields;
    let function = teseladb_sqlfn::scalar::core::union_extract();
    let fields = UnionFields::try_new(
        vec![0, 1],
        vec![Field::new("i", DataType::Int32, true), Field::new("s", DataType::Utf8, true)],
    )
    .expect("fields");
    let union: ArrayRef = Rc::new(
        UnionArray::try_new(
            fields,
            ScalarBuffer::from(vec![0i8, 1, 0]),
            None,
            vec![
                Rc::new(Int32Array::from(vec![Some(1), None, Some(3)])) as ArrayRef,
                Rc::new(StringArray::from(vec![None, Some("b"), None])) as ArrayRef,
            ],
        )
        .expect("a union"),
    );
    let name = |n: &str| scalar(ScalarValue::Utf8(Some(n.to_string())));
    let ints = call(&function, vec![ColumnarValue::Array(Rc::clone(&union)), name("i")], 3)?;
    assert_eq!(
        rows(&ints),
        vec![ScalarValue::Int32(Some(1)), ScalarValue::Int32(None), ScalarValue::Int32(Some(3))]
    );
    assert_error(
        invoke(&function, vec![ColumnarValue::Array(Rc::clone(&union))], 3),
        "expects 2 arguments",
    );
    assert_error(
        invoke(&function, vec![scalar(ScalarValue::Int32(Some(1))), name("i")], 1),
        "must be a union",
    );
    assert_error(
        invoke(&function, vec![ColumnarValue::Array(union), scalar(ScalarValue::Utf8(None))], 3),
        "non-null string literal",
    );
    Ok(())
}

#[test]
fn union_tag_names_the_member_each_row_holds() -> Result<()> {
    use teseladb_columns::array::{Int32Array, StringArray, UnionArray};
    use teseladb_columns::buffer::ScalarBuffer;
    use teseladb_columns::datatypes::UnionFields;
    let fields = UnionFields::try_new(
        vec![3, 7],
        vec![Field::new("i", DataType::Int32, true), Field::new("s", DataType::Utf8, true)],
    )
    .expect("fields");
    let union: ArrayRef = Rc::new(
        UnionArray::try_new(
            fields,
            ScalarBuffer::from(vec![3i8, 7]),
            None,
            vec![
                Rc::new(Int32Array::from(vec![Some(1), None])) as ArrayRef,
                Rc::new(StringArray::from(vec![None, Some("b")])) as ArrayRef,
            ],
        )
        .expect("a union"),
    );
    let tags =
        call(&teseladb_sqlfn::scalar::core::union_tag(), vec![ColumnarValue::Array(union)], 2)?;
    let tags = teseladb_columns::compute::cast(tags.as_ref(), &DataType::Utf8)?;
    assert_eq!(rows(&tags), vec![ScalarValue::from("i"), ScalarValue::from("s")]);
    Ok(())
}

/// Asserts that `result` failed with a message that contains `text`.
pub fn assert_error<T: std::fmt::Debug>(result: Result<T>, text: &str) {
    let error = result.expect_err(text);
    assert!(error.to_string().contains(text), "{error} does not say {text}");
}
