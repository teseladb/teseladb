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

#[test]
fn trims_remove_the_characters_of_their_pattern_from_their_side() -> Result<()> {
    let trims = [
        (string::btrim(), ["hi", "ah", "a", "hi"]),
        (string::ltrim(), ["hixx", "ahé", "axy", "hi  "]),
        (string::rtrim(), ["xxhi", "éah", "xya", "  hi"]),
    ];
    for kind in &TEXT_KINDS {
        for (function, expected) in &trims {
            let name = function.name().to_string();
            // A pattern for each row: one ASCII character, a non-ASCII one, several, and null.
            let strings =
                array(texts(kind, &[Some("xxhixx"), Some("éahé"), Some("xyaxy"), Some("x"), None]));
            let patterns = array(texts(kind, &[Some("x"), Some("é"), Some("yx"), None, Some("x")]));
            let found = call(function, vec![strings, patterns], 5)?;
            let want: Vec<Option<&str>> =
                vec![Some(expected[0]), Some(expected[1]), Some(expected[2]), None, None];
            assert_eq!(rows(&found), texts(kind, &want), "{name} {kind}");
            // Spaces by default.
            let found = call(function, vec![array(texts(kind, &[Some("  hi  "), None]))], 2)?;
            let spaced = match name.as_str() {
                "btrim" => expected[3],
                "ltrim" => "hi  ",
                _ => "  hi",
            };
            assert_eq!(rows(&found), texts(kind, &[Some(spaced), None]), "{name} {kind}");
            // A constant null pattern makes every row null.
            let found = call(
                function,
                vec![
                    array(texts(kind, &[Some("xhix"), Some("x")])),
                    scalar(texts(kind, &[None]).remove(0)),
                ],
                2,
            )?;
            assert_eq!(rows(&found), texts(kind, &[None, None]), "{name} {kind}");
        }
    }
    // Patterns of another length than the texts are refused.
    let strings = ColumnarValue::Array(ScalarValue::iter_to_array(texts(
        &TEXT_KINDS[0],
        &[Some("a"), Some("b"), Some("c")],
    ))?);
    let patterns = ColumnarValue::Array(ScalarValue::iter_to_array(texts(
        &TEXT_KINDS[0],
        &[Some("a"), Some("b")],
    ))?);
    assert!(call(&string::btrim(), vec![strings, patterns], 3).is_err());
    Ok(())
}

#[test]
fn case_conversion_handles_letters_beyond_ascii_and_dictionaries() -> Result<()> {
    let lower = string::lower();
    let upper = string::upper();
    for kind in &TEXT_KINDS {
        let long = "ÁRBOL Y ΣΟΦΙΑ, A LONG MIXED VALUE";
        let with_nulls = array(texts(kind, &[Some("ÑANDÚ"), None, Some(long), Some("ABC")]));
        let found = call(&lower, vec![with_nulls], 4)?;
        assert_eq!(
            rows(&found),
            texts(kind, &[Some("ñandú"), None, Some(&long.to_lowercase()), Some("abc")]),
            "{kind}"
        );
        let without_nulls = array(texts(kind, &[Some("ñandú"), Some("abc")]));
        let found = call(&upper, vec![without_nulls], 2)?;
        assert_eq!(rows(&found), texts(kind, &[Some("ÑANDÚ"), Some("ABC")]), "{kind}");
        let found = call(&upper, vec![array(texts(kind, &[Some("a long ascii value here")]))], 1)?;
        assert_eq!(rows(&found), texts(kind, &[Some("A LONG ASCII VALUE HERE")]), "{kind}");
    }
    // A dictionary of texts converts its values.
    let dictionary = ScalarValue::Dictionary(
        Box::new(teseladb_columns::datatypes::DataType::Int32),
        Box::new(text("Ñu")),
    );
    let found = call(&lower, vec![scalar(dictionary.clone())], 1)?;
    assert_eq!(
        rows(&found),
        vec![ScalarValue::Dictionary(
            Box::new(teseladb_columns::datatypes::DataType::Int32),
            Box::new(text("ñu"))
        )]
    );
    let found = call(&lower, vec![array(vec![dictionary.clone(), dictionary])], 2)?;
    assert_eq!(rows(&found).len(), 2);
    assert_eq!(
        rows(&found)[1],
        ScalarValue::Dictionary(
            Box::new(teseladb_columns::datatypes::DataType::Int32),
            Box::new(text("ñu"))
        )
    );
    Ok(())
}

fn some_bytes(value: &[u8]) -> Option<&[u8]> {
    Some(value)
}

fn bytes_of(kind: &teseladb_columns::datatypes::DataType, value: Option<&[u8]>) -> ScalarValue {
    use teseladb_columns::datatypes::DataType;
    let value = value.map(<[u8]>::to_vec);
    match kind {
        DataType::Binary => ScalarValue::Binary(value),
        DataType::LargeBinary => ScalarValue::LargeBinary(value),
        _ => ScalarValue::BinaryView(value),
    }
}

#[test]
fn concat_joins_texts_and_bytes_skipping_nulls() -> Result<()> {
    use teseladb_columns::datatypes::DataType;
    let concat = string::concat();
    // Values longer than a view holds inline.
    let found = call(
        &concat,
        vec![
            array(texts(&DataType::Utf8View, &[Some("abcdefgh"), None])),
            array(texts(&DataType::Utf8View, &[Some("ijklmnop"), Some("x")])),
        ],
        2,
    )?;
    assert_eq!(rows(&found), texts(&DataType::Utf8View, &[Some("abcdefghijklmnop"), Some("x")]));
    for kind in [DataType::Binary, DataType::LargeBinary, DataType::BinaryView] {
        let with_null = array(vec![bytes_of(&kind, some_bytes(b"ab")), bytes_of(&kind, None)]);
        let full =
            array(vec![bytes_of(&kind, some_bytes(b"cd")), bytes_of(&kind, some_bytes(b"ef"))]);
        let found = call(&concat, vec![with_null, full.clone()], 2)?;
        assert_eq!(
            rows(&found),
            vec![bytes_of(&kind, some_bytes(b"abcd")), bytes_of(&kind, some_bytes(b"ef"))],
            "{kind}"
        );
        let found = call(&concat, vec![full, scalar(bytes_of(&kind, some_bytes(b"!")))], 2)?;
        assert_eq!(
            rows(&found),
            vec![bytes_of(&kind, some_bytes(b"cd!")), bytes_of(&kind, some_bytes(b"ef!"))],
            "{kind}"
        );
        let found = crate::invoke(
            &concat,
            vec![
                scalar(bytes_of(&kind, some_bytes(b"a"))),
                scalar(bytes_of(&kind, some_bytes(b"b"))),
            ],
            1,
        )?;
        let ColumnarValue::Scalar(found) = found else { panic!("a scalar") };
        assert_eq!(found, bytes_of(&kind, some_bytes(b"ab")), "{kind}");
    }
    // A number among texts is not a text.
    assert!(
        crate::invoke(&concat, vec![scalar(text("a")), scalar(ScalarValue::Int64(Some(5)))], 1)
            .is_err()
    );
    Ok(())
}
