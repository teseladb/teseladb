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

/// The texts of `rows`, whatever kind of text they are.
fn plain(rows: Vec<ScalarValue>) -> Vec<Option<String>> {
    rows.iter().map(|row| row.try_as_str().flatten().map(str::to_string)).collect()
}

#[test]
fn overlay_places_a_text_over_characters_of_another() -> Result<()> {
    let overlay = teseladb_sqlfn::scalar::core::overlay();
    for kind in &TEXT_KINDS {
        let strings = array(texts(
            kind,
            &[Some("Txxxxas"), Some("ñandú€x"), Some("abcdef"), None, Some("abc")],
        ));
        let placing = array(texts(kind, &[Some("hom"), Some("ab"), Some("X"), Some("q"), None]));
        let from = ColumnarValue::Array(Rc::new(Int64Array::from(vec![2, 2, 3, 1, 1])));
        let count = ColumnarValue::Array(Rc::new(Int64Array::from(vec![4, 3, -1, 1, 1])));
        let found = call(&overlay, vec![strings, placing, from, count], 5)?;
        let want = |v: &str| Some(v.to_string());
        assert_eq!(
            plain(rows(&found)),
            vec![want("Thomas"), want("ñabú€x"), want("abXbcdef"), None, None],
            "{kind}"
        );
        // Without a count, as many characters as the text placed.
        let strings = array(texts(kind, &[Some("Txxxxas"), Some("ñandú")]));
        let placing = array(texts(kind, &[Some("hom"), Some("éé")]));
        let from = ColumnarValue::Array(Rc::new(Int64Array::from(vec![2, 1])));
        let found = call(&overlay, vec![strings, placing, from], 2)?;
        assert_eq!(plain(rows(&found)), vec![want("Thomxas"), want("ééndú")], "{kind}");
        // Positions start at one.
        let found = call(
            &overlay,
            vec![
                array(texts(kind, &[Some("abc")])),
                array(texts(kind, &[Some("x")])),
                ColumnarValue::Array(Rc::new(Int64Array::from(vec![0]))),
            ],
            1,
        );
        assert_error(found, "start position must be at least 1");
    }
    Ok(())
}

/// A case of the pads: string, length, fill, lpad, rpad.
type PadCase =
    (Option<&'static str>, i64, &'static str, Option<&'static str>, Option<&'static str>);

#[test]
fn pads_fill_or_cut_each_row_to_its_length() -> Result<()> {
    let cases: [PadCase; 11] = [
        (Some("hi"), 5, "xy", Some("xyxhi"), Some("hixyx")),
        (Some("hello"), 3, "z", Some("hel"), Some("hel")),
        (Some("ñu"), 4, "é", Some("ééñu"), Some("ñuéé")),
        (Some("é"), 3, "", Some("é"), Some("é")),
        (Some("ab"), 0, "x", Some(""), Some("")),
        (None, 2, "x", None, None),
        (Some("hi"), 4, "xyz", Some("xyhi"), Some("hixy")),
        (Some("ab"), 5, "", Some("ab"), Some("ab")),
        (Some("ñ"), 4, "éa", Some("éaéñ"), Some("ñéaé")),
        (Some("ñandú"), 2, "x", Some("ña"), Some("ña")),
        (Some("abc"), 3, "x", Some("abc"), Some("abc")),
    ];
    let lpad = unicode::lpad();
    let rpad = unicode::rpad();
    for kind in &TEXT_KINDS {
        let strings: Vec<Option<&str>> = cases.iter().map(|case| case.0).collect();
        let fills: Vec<Option<&str>> = cases.iter().map(|case| Some(case.2)).collect();
        let lengths: Vec<i64> = cases.iter().map(|case| case.1).collect();
        for (function, side) in [(&lpad, 3), (&rpad, 4)] {
            let found = call(
                function,
                vec![
                    array(texts(kind, &strings)),
                    ColumnarValue::Array(Rc::new(Int64Array::from(lengths.clone()))),
                    array(texts(kind, &fills)),
                ],
                cases.len(),
            )?;
            let expected: Vec<Option<String>> = cases
                .iter()
                .map(|case| if side == 3 { case.3 } else { case.4 }.map(str::to_string))
                .collect();
            assert_eq!(plain(rows(&found)), expected, "{} {kind}", function.name());
        }
        // A constant empty fill leaves a short text with letters beyond ASCII as it is.
        let found = call(
            &lpad,
            vec![
                array(texts(kind, &[Some("ñ")])),
                scalar(int(5)),
                scalar(texts(kind, &[Some("")]).remove(0)),
            ],
            1,
        )?;
        assert_eq!(plain(rows(&found)), vec![Some("ñ".to_string())], "{kind}");
    }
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

#[test]
fn coalesce_over_columns_takes_each_row_s_first_value() -> Result<()> {
    let coalesce = teseladb_sqlfn::scalar::core::coalesce();
    let column =
        |values: Vec<Option<i64>>| array(values.into_iter().map(ScalarValue::Int64).collect());
    let found = call(
        &coalesce,
        vec![
            column(vec![None, Some(2), None]),
            scalar(ScalarValue::Int64(None)),
            column(vec![Some(5), Some(6), None]),
            scalar(int(9)),
        ],
        3,
    )?;
    assert_eq!(rows(&found), vec![int(5), int(2), int(9)]);
    // A column with no null answers every row: what follows is not read.
    let found = call(&coalesce, vec![column(vec![Some(1)]), column(vec![Some(7)])], 1)?;
    assert_eq!(rows(&found), vec![int(1)]);
    Ok(())
}

#[test]
fn greatest_and_least_over_columns_take_each_row_s_extreme_and_pass_over_nulls() -> Result<()> {
    let column =
        |values: Vec<Option<i64>>| array(values.into_iter().map(ScalarValue::Int64).collect());
    let greatest = teseladb_sqlfn::scalar::core::greatest();
    let least = teseladb_sqlfn::scalar::core::least();
    let with_null = || column(vec![Some(1), Some(5), None]);
    let full = || column(vec![Some(3), Some(2), Some(4)]);
    let found = call(&greatest, vec![with_null(), full()], 3)?;
    assert_eq!(rows(&found), vec![int(3), int(5), int(4)]);
    let found = call(&least, vec![with_null(), full()], 3)?;
    assert_eq!(rows(&found), vec![int(1), int(2), int(4)]);
    let other = || column(vec![Some(0), Some(9), Some(4)]);
    assert_eq!(rows(&call(&greatest, vec![full(), other()], 3)?), vec![int(3), int(9), int(4)]);
    assert_eq!(rows(&call(&least, vec![full(), other()], 3)?), vec![int(0), int(2), int(4)]);
    Ok(())
}

#[test]
fn concat_ws_of_bytes_skips_null_values_and_a_null_separator_gives_null() -> Result<()> {
    use teseladb_columns::datatypes::DataType;
    let concat_ws = string::concat_ws();
    let bytes = |value: Option<&[u8]>| scalar(ScalarValue::Binary(value.map(<[u8]>::to_vec)));
    let one = |args| match crate::invoke(&concat_ws, args, 1) {
        Ok(ColumnarValue::Scalar(value)) => value,
        other => panic!("a scalar: {other:?}"),
    };
    let joined = one(vec![bytes(Some(b",")), bytes(Some(b"a")), bytes(None), bytes(Some(b"b"))]);
    assert_eq!(joined, ScalarValue::Binary(Some(b"a,b".to_vec())));
    assert!(one(vec![bytes(None), bytes(Some(b"a"))]).is_null());
    // Over a column, a null constant among the values is left out.
    let column = array(texts(&DataType::Utf8, &[Some("x"), Some("y")]));
    let found =
        call(&concat_ws, vec![scalar(text(",")), column, scalar(ScalarValue::Utf8(None))], 2)?;
    assert_eq!(rows(&found), texts(&DataType::Utf8, &[Some("x"), Some("y")]));
    Ok(())
}

#[test]
fn concat_over_a_column_skips_null_constants_of_any_kind() -> Result<()> {
    use teseladb_columns::datatypes::DataType;
    let concat = string::concat();
    let column = array(texts(&DataType::Utf8, &[Some("a"), Some("b")]));
    for null in [ScalarValue::Utf8(None), ScalarValue::Null] {
        let found = call(&concat, vec![column.clone(), scalar(null)], 2)?;
        assert_eq!(rows(&found), texts(&DataType::Utf8, &[Some("a"), Some("b")]));
    }
    let large = array(texts(&DataType::LargeUtf8, &[Some("x"), None]));
    let found = call(&concat, vec![large, scalar(ScalarValue::LargeUtf8(Some("!".into())))], 2)?;
    assert_eq!(rows(&found), texts(&DataType::LargeUtf8, &[Some("x!"), Some("!")]));
    let bytes = array(vec![ScalarValue::Binary(Some(b"c".to_vec()))]);
    let found = call(&concat, vec![bytes, scalar(ScalarValue::Binary(None))], 1)?;
    assert_eq!(rows(&found), vec![ScalarValue::Binary(Some(b"c".to_vec()))]);
    Ok(())
}

#[test]
fn replace_reads_bytes_as_text_and_a_null_constant_gives_null_rows() -> Result<()> {
    let replace = string::replace();
    // Bytes and text pair to text at each step: bytes, text, then bytes again.
    let bytes = array(vec![ScalarValue::Binary(Some(b"abcb".to_vec()))]);
    let to = scalar(ScalarValue::Binary(Some(b"x".to_vec())));
    let found = call(&replace, vec![bytes, scalar(text("b")), to], 1)?;
    assert_eq!(plain(rows(&found)), vec![Some("axcx".to_string())]);
    // Bytes with two texts find no common type at the second step.
    let bytes = array(vec![ScalarValue::Binary(Some(b"abcb".to_vec()))]);
    assert_error(
        call(&replace, vec![bytes, scalar(text("b")), scalar(text("x"))], 1),
        "Unsupported data types for replace",
    );

    let strings = array(vec![text("abc"), text("b")]);
    let found =
        call(&replace, vec![strings, scalar(ScalarValue::Utf8(None)), scalar(text("x"))], 2)?;
    assert_eq!(plain(rows(&found)), vec![None, None]);
    Ok(())
}

#[test]
fn a_pad_with_lengths_for_each_row_takes_at_most_three_arguments() {
    let rpad = unicode::rpad();
    let four = vec![
        array(texts(&TEXT_KINDS[0], &[Some("a")])),
        ColumnarValue::Array(Rc::new(Int64Array::from(vec![3]))),
        scalar(text("x")),
        scalar(text("y")),
    ];
    assert_error(call(&rpad, four, 1), "rpad was called with 4 arguments");
}
