//! The functions of texts over the three kinds of text.

use std::rc::Rc;

use teseladb_columns::array::{Int64Array, new_empty_array};
use teseladb_sqlfn::scalar::{string, unicode};
use teseladb_sqlplan::common::{Result, ScalarValue};
use teseladb_sqlplan::expr::{ColumnarValue, ScalarUDF};

use crate::{TEXT_KINDS, array, assert_error, call, rows, scalar, texts};

fn text(value: &str) -> ScalarValue {
    ScalarValue::Utf8(Some(value.to_string()))
}

fn int(value: i64) -> ScalarValue {
    ScalarValue::Int64(Some(value))
}

/// Calls `function` on a column of texts of `kind` with a constant second and third argument.
fn on_column(
    function: &ScalarUDF,
    kind: &teseladb_columns::datatypes::DataType,
    values: &[Option<&str>],
    second: ScalarValue,
    third: ScalarValue,
) -> Result<Vec<ScalarValue>> {
    let column = if values.is_empty() {
        ColumnarValue::Array(new_empty_array(kind))
    } else {
        array(texts(kind, values))
    };
    Ok(rows(&call(function, vec![column, scalar(second), scalar(third)], values.len())?))
}

const SPLIT_INPUT: [Option<&str>; 4] = [Some("a,b,c"), None, Some("x"), Some("left::right side")];

#[test]
fn split_part_takes_the_field_at_a_constant_position() -> Result<()> {
    let split = string::split_part();
    let cases: [(&str, i64, [Option<&str>; 4]); 8] = [
        (",", 2, [Some("b"), None, Some(""), Some("")]),
        (",", -1, [Some("c"), None, Some("x"), Some("left::right side")]),
        (",", 4, [Some(""), None, Some(""), Some("")]),
        (",", -4, [Some(""), None, Some(""), Some("")]),
        ("::", 2, [Some(""), None, Some(""), Some("right side")]),
        ("::", -2, [Some(""), None, Some(""), Some("left")]),
        ("", 1, [Some("a,b,c"), None, Some("x"), Some("left::right side")]),
        ("", 2, [Some(""), None, Some(""), Some("")]),
    ];
    for kind in &TEXT_KINDS {
        for (delimiter, position, expected) in &cases {
            let got = on_column(&split, kind, &SPLIT_INPUT, text(delimiter), int(*position))?;
            assert_eq!(got, texts(kind, expected), "{kind} {delimiter:?} {position}");
        }
        let got = on_column(&split, kind, &SPLIT_INPUT, text(""), int(-1))?;
        assert_eq!(got, texts(kind, &SPLIT_INPUT), "{kind}");
        // A column without nulls.
        let got = on_column(&split, kind, &[Some("p,q")], text(","), int(1))?;
        assert_eq!(got, texts(kind, &[Some("p")]), "{kind}");
        // A null delimiter or position makes every row null.
        for (delimiter, position) in
            [(ScalarValue::Utf8(None), int(1)), (text(","), ScalarValue::Int64(None))]
        {
            let got = on_column(&split, kind, &SPLIT_INPUT, delimiter, position)?;
            assert_eq!(got, texts(kind, &[None, None, None, None]), "{kind}");
        }
        // No rows give no rows.
        let got = on_column(&split, kind, &[], text(","), int(1))?;
        assert!(got.is_empty());
        assert_error(on_column(&split, kind, &SPLIT_INPUT, text(","), int(0)), "must not be zero");
    }
    assert_error(
        on_column(&split, &TEXT_KINDS[0], &SPLIT_INPUT, int(1), int(1)),
        "Unsupported delimiter type",
    );
    assert_error(
        on_column(&split, &TEXT_KINDS[0], &SPLIT_INPUT, text(","), ScalarValue::Int32(Some(1))),
        "Unsupported position type",
    );
    Ok(())
}

#[test]
fn split_part_takes_the_field_of_each_row_with_its_own_delimiter() -> Result<()> {
    let split = string::split_part();
    for kind in &TEXT_KINDS {
        let strings = array(texts(kind, &[Some("a,b"), Some("c::d"), None]));
        let delimiters = array(texts(kind, &[Some(","), Some("::"), Some(",")]));
        let found = call(&split, vec![strings, delimiters, scalar(int(-1))], 3)?;
        assert_eq!(rows(&found), texts(kind, &[Some("b"), Some("d"), None]), "{kind}");
    }
    Ok(())
}

const INDEX_INPUT: [Option<&str>; 4] = [Some("www.apache.org"), None, Some("a::b::c"), Some("")];

#[test]
fn substr_index_cuts_at_a_constant_count_of_delimiters() -> Result<()> {
    let index = unicode::substr_index();
    let cases: [(&str, i64, [Option<&str>; 4]); 8] = [
        (".", 1, [Some("www"), None, Some("a::b::c"), Some("")]),
        (".", -2, [Some("apache.org"), None, Some("a::b::c"), Some("")]),
        ("::", 2, [Some("www.apache.org"), None, Some("a::b"), Some("")]),
        ("::", -1, [Some("www.apache.org"), None, Some("c"), Some("")]),
        ("::", 5, [Some("www.apache.org"), None, Some("a::b::c"), Some("")]),
        ("::", -5, [Some("www.apache.org"), None, Some("a::b::c"), Some("")]),
        ("", 1, [Some(""), None, Some(""), Some("")]),
        (".", 0, [Some(""), None, Some(""), Some("")]),
    ];
    for kind in &TEXT_KINDS {
        for (delimiter, count, expected) in &cases {
            let got = on_column(&index, kind, &INDEX_INPUT, text(delimiter), int(*count))?;
            assert_eq!(got, texts(kind, expected), "{kind} {delimiter:?} {count}");
        }
        for (delimiter, count) in
            [(ScalarValue::Utf8(None), int(1)), (text("."), ScalarValue::Int64(None))]
        {
            let got = on_column(&index, kind, &INDEX_INPUT, delimiter, count)?;
            assert_eq!(got, texts(kind, &[None, None, None, None]), "{kind}");
        }
        let got = on_column(&index, kind, &[], text("."), int(1))?;
        assert!(got.is_empty());
    }
    assert_error(
        on_column(&index, &TEXT_KINDS[0], &INDEX_INPUT, int(1), int(1)),
        "Unsupported delimiter type",
    );
    assert_error(
        on_column(&index, &TEXT_KINDS[0], &INDEX_INPUT, text("."), ScalarValue::Int32(Some(1))),
        "Unsupported count type",
    );
    Ok(())
}

#[test]
fn substr_index_cuts_each_row_at_its_own_delimiter_and_count() -> Result<()> {
    let index = unicode::substr_index();
    for kind in &TEXT_KINDS {
        let strings = array(texts(
            kind,
            &[
                Some("www.apache.org"),
                Some("a::b::c"),
                Some("a::b::c"),
                Some("x"),
                None,
                Some("y.z"),
            ],
        ));
        let delimiters = array(texts(
            kind,
            &[Some("."), Some("::"), Some("::"), Some(""), Some("."), Some(".")],
        ));
        let counts: ColumnarValue =
            ColumnarValue::Array(Rc::new(Int64Array::from(vec![-1, 2, -1, 1, 1, 0])));
        let found = call(&index, vec![strings, delimiters, counts], 6)?;
        assert_eq!(
            rows(&found),
            texts(kind, &[Some("org"), Some("a::b"), Some("c"), Some(""), None, Some("")]),
            "{kind}"
        );
    }
    Ok(())
}
