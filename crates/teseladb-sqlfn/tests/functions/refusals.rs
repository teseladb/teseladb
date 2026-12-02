//! Arguments that planning never gives a function but a direct call can (025 T043, T212): too few or too many,
//! of another type or kind of text than the others, or of other lengths. Each is refused as the original refuses
//! it.

use std::rc::Rc;

use teseladb_columns::array::{ArrayRef, Int32Array, Int64Array, Scalar, StringArray};
use teseladb_columns::datatypes::{DataType, Field};
use teseladb_sqlfn::scalar::kernels::regexp::{regexp_is_match, regexp_match};
use teseladb_sqlfn::scalar::regex::regexpcount::regexp_count_func;
use teseladb_sqlfn::scalar::regex::regexpinstr::regexp_instr_func;
use teseladb_sqlplan::common::config::ConfigOptions;
use teseladb_sqlplan::common::{Result, ScalarValue};
use teseladb_sqlplan::expr::{ColumnarValue, ReturnFieldArgs, ScalarFunctionArgs, ScalarUDF};

use crate::{TEXT_KINDS, array, assert_error, invoke, scalar, texts};

fn text_array(kind: &DataType, values: &[Option<&str>]) -> ArrayRef {
    ScalarValue::iter_to_array(texts(kind, values)).expect("texts")
}

#[test]
fn regexp_kernels_refuse_patterns_and_flags_that_do_not_match_their_values() {
    let two = StringArray::from(vec!["a", "b"]);
    let one = StringArray::from(vec!["a"]);
    let error = regexp_is_match(&two, &one, None::<&StringArray>).expect_err("other lengths");
    assert!(error.to_string().contains("different length"), "{error}");

    let values = text_array(&DataType::Utf8, &[Some("abc")]);
    let large = text_array(&DataType::LargeUtf8, &[Some("b")]);
    let pattern = text_array(&DataType::Utf8, &[Some("b")]);
    let error = regexp_match(values.as_ref(), &large, None).expect_err("another kind of text");
    assert!(error.to_string().contains("both array and pattern"), "{error}");
    let flags = Scalar::new(text_array(&DataType::Utf8, &[Some("i")]));
    let error = regexp_match(values.as_ref(), &pattern, Some(&flags))
        .expect_err("scalar flags, array pattern");
    assert!(error.to_string().contains("either scalar or array"), "{error}");
    let large_flags = text_array(&DataType::LargeUtf8, &[Some("i")]);
    let error = regexp_match(values.as_ref(), &pattern, Some(&large_flags))
        .expect_err("flags of another kind of text");
    assert!(error.to_string().contains("both pattern and flags"), "{error}");
}

#[test]
fn regexp_instr_and_count_refuse_flags_of_another_kind_of_text_and_a_wrong_count() {
    let values = text_array(&DataType::Utf8, &[Some("abc")]);
    assert_error(regexp_instr_func(&[Rc::clone(&values)]), "at least 2 and at most 6");
    let number: ArrayRef = Rc::new(Int64Array::from(vec![1]));
    for kind in &TEXT_KINDS {
        let other = if *kind == DataType::Utf8 { DataType::LargeUtf8 } else { DataType::Utf8 };
        let text = text_array(kind, &[Some("abc")]);
        let pattern = text_array(kind, &[Some("b")]);
        let flags = text_array(&other, &[Some("i")]);
        assert_error(
            regexp_instr_func(&[
                Rc::clone(&text),
                Rc::clone(&pattern),
                Rc::clone(&number),
                Rc::clone(&number),
                Rc::clone(&flags),
            ]),
            "data types of the values, regex_array, and flags_array to match",
        );
        if *kind != DataType::Utf8 {
            assert!(regexp_count_func(&[text, pattern, Rc::clone(&number), flags]).is_err());
        }
    }
}

/// Calls `function` on `args` as an executor would after planning chose `returns` as its type, without asking the
/// function for that type first.
fn call_returning(
    function: &ScalarUDF,
    args: Vec<ColumnarValue>,
    returns: DataType,
) -> Result<ColumnarValue> {
    let arg_fields = args
        .iter()
        .enumerate()
        .map(|(index, arg)| Rc::new(Field::new(format!("a{index}"), arg.data_type(), true)))
        .collect();
    function.invoke_with_args(ScalarFunctionArgs {
        args,
        arg_fields,
        number_rows: 1,
        return_field: Rc::new(Field::new("r", returns, true)),
        config_options: Rc::new(ConfigOptions::default()),
    })
}

#[test]
fn functions_called_with_a_wrong_count_of_arguments_refuse_them() {
    use teseladb_sqlfn::scalar::{core, datetime, math, nested};
    let text = || scalar(ScalarValue::Utf8(Some("abc".into())));
    assert_error(call_returning(&core::coalesce(), vec![], DataType::Int64), "coalesce");
    assert_error(call_returning(&datetime::to_date(), vec![], DataType::Date32), "to_date");
    assert_error(call_returning(&datetime::to_unixtime(), vec![], DataType::Int64), "to_unixtime");
    assert_error(
        call_returning(&core::overlay(), vec![text(), text()], DataType::Utf8),
        "requires 3 or 4",
    );
    let float = || array(vec![ScalarValue::Float64(Some(1.5))]);
    assert_error(
        call_returning(&math::trunc(), vec![float(), float(), float()], DataType::Float64),
        "one or two arguments",
    );
    assert_error(
        call_returning(&nested::arrays_zip::arrays_zip_udf(), vec![], DataType::Null),
        "at least one",
    );
    assert_error(core::r#struct().return_type(&[]), "at least one argument");
    assert_error(nested::arrays_zip::arrays_zip_udf().return_type(&[]), "at least one argument");
}

#[test]
fn encoding_a_null_typed_value_gives_a_null_of_its_type() -> Result<()> {
    use teseladb_columns::array::NullArray;
    use teseladb_sqlfn::scalar::encoding;
    let nulls = || ColumnarValue::Array(Rc::new(NullArray::new(1)));
    let hex = || scalar(ScalarValue::Utf8(Some("hex".into())));
    let encoded = call_returning(&encoding::encode(), vec![nulls(), hex()], DataType::Utf8)?;
    assert!(matches!(encoded, ColumnarValue::Scalar(ScalarValue::Utf8(None))));
    let decoded = call_returning(&encoding::decode(), vec![nulls(), hex()], DataType::Binary)?;
    assert!(matches!(decoded, ColumnarValue::Scalar(ScalarValue::Binary(None))));
    Ok(())
}

#[test]
fn functions_called_with_arguments_of_another_type_refuse_them() {
    let from_unixtime = teseladb_sqlfn::scalar::datetime::from_unixtime(&ConfigOptions::default());
    let int32 = ColumnarValue::Array(Rc::new(Int32Array::from(vec![1])));
    assert_error(invoke(&from_unixtime, vec![int32], 1), "Unsupported data type");
    let seconds = array(vec![ScalarValue::Int64(Some(1))]);
    let zone = scalar(ScalarValue::Utf8(Some("UTC".into())));
    assert_error(
        call_returning(
            &from_unixtime,
            vec![seconds, zone.clone(), zone],
            DataType::Timestamp(teseladb_columns::datatypes::TimeUnit::Second, None),
        ),
        "requires 1 or 2 argument",
    );
}

#[test]
fn metadata_and_structs_refuse_a_wrong_count_or_a_key_that_is_not_a_text() {
    use teseladb_sqlfn::scalar::core;
    let metadata = core::arrow_metadata();
    assert!(metadata.return_type(&[]).is_err());
    let value = || array(vec![ScalarValue::Int32(Some(1))]);
    assert_error(
        call_returning(
            &metadata,
            vec![value(), array(vec![ScalarValue::from("k")])],
            DataType::Utf8,
        ),
        "string literal key",
    );
    assert_error(
        call_returning(&metadata, vec![value(), value(), value()], DataType::Utf8),
        "arrow_metadata",
    );
    let empty = core::named_struct()
        .return_field_from_args(ReturnFieldArgs { arg_fields: &[], scalar_arguments: &[] });
    assert_error(empty, "named_struct");
}

#[test]
fn chr_refuses_codes_that_are_not_characters_also_next_to_null_rows() {
    for code in [-1, 55_296] {
        let codes = ColumnarValue::Array(Rc::new(Int64Array::from(vec![None, Some(code)])));
        let result =
            call_returning(&teseladb_sqlfn::scalar::string::chr(), vec![codes], DataType::Utf8);
        assert_error(result, &format!("invalid Unicode scalar value: {code}"));
    }
}

#[test]
fn greatest_finds_no_common_type_for_a_boolean_and_a_date() {
    let types = [DataType::Boolean, DataType::Date32];
    assert_error(teseladb_sqlfn::scalar::core::greatest().coerce_types(&types), "common type");
}

#[test]
fn regexp_match_of_a_large_text_by_a_text_pattern_takes_the_general_path_and_refuses_it() {
    let values = ColumnarValue::Array(text_array(&DataType::LargeUtf8, &[Some("abc")]));
    let pattern = scalar(ScalarValue::Utf8(Some("b".into())));
    let item = Rc::new(Field::new_list_field(DataType::LargeUtf8, true));
    let result = call_returning(
        &teseladb_sqlfn::scalar::regex::regexp_match(),
        vec![values, pattern],
        DataType::List(item),
    );
    assert_error(result, "both array and pattern");
}

#[test]
fn text_functions_refuse_numbers_that_no_text_type_takes() {
    use teseladb_sqlfn::scalar::string;
    let numbers = || ColumnarValue::Array(Rc::new(Int64Array::from(vec![1])));
    let number_types = [DataType::Int64, DataType::Int64];
    assert!(string::levenshtein().return_type(&number_types).is_err());
    for function in
        [string::levenshtein(), string::starts_with(), string::ends_with(), string::contains()]
    {
        let name = function.name().to_owned();
        let result = call_returning(&function, vec![numbers(), numbers()], DataType::Boolean);
        assert!(result.is_err(), "{name}");
    }
    let replaced =
        call_returning(&string::replace(), vec![numbers(), numbers(), numbers()], DataType::Utf8);
    assert!(replaced.is_err());
}

#[test]
fn a_levenshtein_distance_with_a_short_side_of_other_characters_takes_the_general_path()
-> Result<()> {
    let distance = invoke(
        &teseladb_sqlfn::scalar::string::levenshtein(),
        vec![array(vec![ScalarValue::from("é")]), array(vec![ScalarValue::from("hallo")])],
        1,
    )?;
    assert!(matches!(distance, ColumnarValue::Array(_)));
    assert_eq!(crate::rows(&distance.into_array(1)?), vec![ScalarValue::Int32(Some(5))]);
    Ok(())
}
