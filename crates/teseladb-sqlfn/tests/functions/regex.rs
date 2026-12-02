//! The functions of regular expressions with each argument constant or one per row.

use std::rc::Rc;

use teseladb_columns::array::{ArrayRef, AsArray, Int64Array};
use teseladb_columns::datatypes::{DataType, Int64Type};
use teseladb_sqlfn::scalar::regex;
use teseladb_sqlfn::scalar::regex::regexpcount::regexp_count_func;
use teseladb_sqlplan::common::{Result, ScalarValue};
use teseladb_sqlplan::expr::{ColumnarValue, ScalarUDFImpl};

use crate::{TEXT_KINDS, array, scalar, texts};

fn strings(kind: &DataType, values: &[Option<&str>]) -> ArrayRef {
    ScalarValue::iter_to_array(texts(kind, values)).expect("texts of one kind")
}

fn starts(values: &[Option<i64>]) -> ArrayRef {
    Rc::new(Int64Array::from(values.to_vec()))
}

fn counts(args: &[ArrayRef]) -> Result<Vec<Option<i64>>> {
    Ok(regexp_count_func(args)?.as_primitive::<Int64Type>().iter().collect())
}

const VALUES: [Option<&str>; 3] = [Some("abcabc"), Some("ABC"), None];

#[test]
fn regexp_count_counts_with_each_argument_per_row_or_constant() -> Result<()> {
    for kind in &TEXT_KINDS {
        let values = strings(kind, &VALUES);
        let text = |items: &[Option<&str>]| strings(kind, items);
        let with = |args: Vec<ArrayRef>| {
            let mut all = vec![Rc::clone(&values)];
            all.extend(args);
            counts(&all)
        };
        // A pattern for each row.
        assert_eq!(with(vec![text(&[Some("b"), None, Some("c")])])?, vec![Some(2), None, None]);
        let flags = text(&[Some("s"), Some("i"), None]);
        assert_eq!(
            with(vec![
                text(&[Some("b"), Some("b"), Some("b")]),
                starts(&[Some(1)]),
                Rc::clone(&flags)
            ])?,
            vec![Some(2), Some(1), None]
        );
        assert_eq!(
            with(vec![text(&[Some("b"), None, Some("b")]), starts(&[Some(2), Some(1), Some(1)])])?,
            vec![Some(2), None, None]
        );
        assert_eq!(
            with(vec![
                text(&[Some("b"), Some("B"), Some("b")]),
                starts(&[Some(4), Some(1), Some(1)]),
                Rc::clone(&flags)
            ])?,
            vec![Some(1), Some(1), None]
        );
        // One pattern for every row, with starts or flags per row.
        let one = text(&[Some("b")]);
        assert_eq!(
            with(vec![Rc::clone(&one), starts(&[Some(1)]), text(&[None, Some("i"), Some("s")])])?,
            vec![None, Some(1), None]
        );
        assert_eq!(
            with(vec![
                Rc::clone(&one),
                starts(&[Some(1), Some(2), Some(1)]),
                text(&[Some("s"), None, Some("i")])
            ])?,
            vec![Some(2), None, None]
        );
        assert_eq!(
            with(vec![Rc::clone(&one), starts(&[Some(1), Some(2), Some(3)])])?,
            vec![Some(2), Some(0), None]
        );
    }
    Ok(())
}

#[test]
fn regexp_count_refuses_arguments_of_other_lengths_and_counts() {
    let kind = &DataType::Utf8;
    let values = strings(kind, &VALUES);
    let two = || strings(kind, &[Some("b"), Some("b")]);
    let three = || strings(kind, &[Some("b"), Some("b"), Some("b")]);
    let one = || strings(kind, &[Some("b")]);
    let cases: Vec<(Vec<ArrayRef>, &str)> = vec![
        (vec![two()], "regex_array must be the same length"),
        (
            vec![two(), starts(&[Some(1)]), strings(kind, &[Some("i"), Some("i"), Some("i")])],
            "regex_array",
        ),
        (vec![three(), starts(&[Some(1)]), strings(kind, &[Some("i"), Some("i")])], "flags_array"),
        (vec![two(), starts(&[Some(1), Some(1), Some(1)])], "regex_array"),
        (vec![three(), starts(&[Some(1), Some(1)])], "start_array"),
        (
            vec![
                two(),
                starts(&[Some(1), Some(1), Some(1)]),
                strings(kind, &[Some("i"), Some("i"), Some("i")]),
            ],
            "regex_array",
        ),
        (
            vec![
                three(),
                starts(&[Some(1), Some(1)]),
                strings(kind, &[Some("i"), Some("i"), Some("i")]),
            ],
            "start_array",
        ),
        (
            vec![
                three(),
                starts(&[Some(1), Some(1), Some(1)]),
                strings(kind, &[Some("i"), Some("i")]),
            ],
            "flags_array",
        ),
        (vec![one(), starts(&[Some(1)]), strings(kind, &[Some("i"), Some("i")])], "flags_array"),
        (
            vec![
                one(),
                starts(&[Some(1), Some(1), Some(1)]),
                strings(kind, &[Some("i"), Some("i")]),
            ],
            "flags_array",
        ),
    ];
    for (args, text) in cases {
        let mut all = vec![Rc::clone(&values)];
        all.extend(args);
        let error = regexp_count_func(&all).expect_err(text);
        assert!(error.to_string().contains(text), "{error} does not say {text}");
    }
    assert!(regexp_count_func(&[Rc::clone(&values)]).is_err());
    assert!(
        regexp_count_func(&[Rc::clone(&values), one(), starts(&[Some(1)]), one(), one()]).is_err()
    );
    // Flags of another kind of text than the values.
    let large_flags = strings(&DataType::LargeUtf8, &[Some("i")]);
    assert!(regexp_count_func(&[values, one(), starts(&[Some(1)]), large_flags]).is_err());
}

#[test]
fn regexp_match_refuses_the_global_flag() {
    let matcher = regex::regexp_match();
    for kind in &TEXT_KINDS {
        let values = array(texts(kind, &[Some("abc")]));
        let pattern = scalar(texts(kind, &[Some("b")]).remove(0));
        let flags = array(texts(kind, &[Some("g")]));
        assert!(crate::call(&matcher, vec![values, pattern, flags], 1).is_err(), "{kind}");
    }
}

fn flags_of(values: &ArrayRef) -> Vec<Option<bool>> {
    values.as_boolean().iter().collect()
}

#[test]
fn regexp_like_matches_values_and_patterns_of_any_two_kinds_of_text() -> Result<()> {
    use teseladb_sqlfn::scalar::regex::regexplike::regexp_like;
    for value_kind in &TEXT_KINDS {
        for pattern_kind in &TEXT_KINDS {
            let values = strings(value_kind, &[Some("abc"), Some("xyz"), None]);
            let patterns = strings(pattern_kind, &[Some("^a"), Some("^a"), Some("^a")]);
            let what = format!("{value_kind} {pattern_kind}");
            assert_eq!(
                flags_of(&regexp_like(&[values, patterns])?),
                [Some(true), Some(false), None],
                "{what}"
            );
        }
    }
    let values = strings(&DataType::Utf8, &[Some("abc")]);
    let bad = strings(&DataType::LargeUtf8, &[Some("(")]);
    crate::assert_error(regexp_like(&[Rc::clone(&values), bad]), "missing closing parenthesis");
    crate::assert_error(regexp_like(&[Rc::clone(&values)]), "called with 1 arguments");
    let numbers = starts(&[Some(1)]);
    crate::assert_error(regexp_like(&[numbers, values]), "Unsupported data type");
    Ok(())
}

#[test]
fn regexp_like_over_constants_and_columns_takes_nulls_empty_patterns_and_refuses_numbers() {
    let like = regex::regexp_like();
    let one = |values: Vec<ColumnarValue>| crate::call(&like, values, 1);
    // A null pattern over a column gives nulls; an empty pattern matches anything.
    let column = array(texts(&DataType::Utf8, &[Some("abc")]));
    let none = scalar(ScalarValue::Utf8(None));
    assert_eq!(flags_of(&one(vec![column.clone(), none]).expect("nulls")), [None]);
    let empty = scalar(text(""));
    assert_eq!(flags_of(&one(vec![scalar(text("abc")), empty]).expect("a match")), [Some(true)]);
    // Numbers are not texts, as a pattern or as a column of values.
    let number = scalar(ScalarValue::Int64(Some(1)));
    crate::assert_error(one(vec![scalar(text("1")), number]), "Unsupported data type");
    let numbers = ColumnarValue::Array(starts(&[Some(1)]));
    crate::assert_error(one(vec![numbers, scalar(text("1"))]), "Unsupported data type");
    let null_type = like.return_type(&[DataType::Null, DataType::Utf8]).expect("a type");
    assert_eq!(null_type, DataType::Null);
}

fn text(value: &str) -> ScalarValue {
    ScalarValue::Utf8(Some(value.to_string()))
}

/// The value inside a dictionary scalar, or the scalar itself.
fn unwrapped(value: ScalarValue) -> ScalarValue {
    match value {
        ScalarValue::Dictionary(_, inner) => *inner,
        other => other,
    }
}

#[test]
fn regexp_replace_extracts_a_group_of_an_anchored_pattern_directly() -> Result<()> {
    let replace = regex::regexp_replace();
    let host = r"^https?://(?:www\.)?([^/]+)/.*$";
    let values = array(texts(
        &DataType::Utf8,
        &[
            Some("https://www.example.com/path"),
            Some("ftp://x/y"),
            Some("https://a.com/b\nmore"),
            None,
        ],
    ));
    let found = crate::call(&replace, vec![values, scalar(text(host)), scalar(text(r"\1"))], 4)?;
    assert_eq!(
        crate::rows(&found),
        texts(
            &DataType::Utf8,
            &[Some("example.com"), Some("ftp://x/y"), Some("https://a.com/b\nmore"), None]
        )
    );
    // A group that takes no part in the match gives the empty text.
    let found = crate::call(
        &replace,
        vec![array(vec![text("bcd")]), scalar(text("^(a)?b.*$")), scalar(text(r"\1"))],
        1,
    )?;
    assert_eq!(crate::rows(&found), vec![text("")]);
    // Patterns the direct path does not take: not anchored, without `.*$`, two groups.
    for (pattern, expected) in [("(b)c.*$", "ab"), ("^a(b)c", "bd"), ("^(a)(b).*$", "a")] {
        let found = crate::call(
            &replace,
            vec![array(vec![text("abcd")]), scalar(text(pattern)), scalar(text(r"\1"))],
            1,
        )?;
        assert_eq!(crate::rows(&found), vec![text(expected)], "{pattern}");
    }
    Ok(())
}

#[test]
fn regexp_replace_with_every_argument_per_row() -> Result<()> {
    let replace = regex::regexp_replace();
    for kind in &TEXT_KINDS {
        let column = |values: &[Option<&str>]| array(texts(kind, values));
        let found = crate::call(
            &replace,
            vec![
                column(&[Some("Abca"), Some("abca"), Some("abc"), None]),
                column(&[Some("a"), Some("a"), Some("(z)"), Some("a")]),
                column(&[Some("x"), Some("x"), Some(r"\1"), Some("x")]),
                column(&[Some("i"), Some("g"), Some(""), Some("g")]),
            ],
            4,
        )?;
        assert_eq!(
            crate::rows(&found),
            texts(kind, &[Some("xbca"), Some("xbcx"), Some("abc"), None]),
            "{kind}"
        );
        let found = crate::call(
            &replace,
            vec![
                column(&[Some("abca"), None]),
                column(&[Some("a"), Some("a")]),
                column(&[Some("x"), Some("x")]),
            ],
            2,
        )?;
        assert_eq!(crate::rows(&found), texts(kind, &[Some("xbca"), None]), "{kind}");
    }
    Ok(())
}

#[test]
fn regexp_replace_keeps_dictionaries() -> Result<()> {
    use teseladb_columns::array::{DictionaryArray, Int32Array, StringArray};
    use teseladb_columns::datatypes::Int32Type;
    let replace = regex::regexp_replace();
    // A dictionary with more values than rows, as a filtered batch has.
    let dictionary = DictionaryArray::<Int32Type>::try_new(
        Int32Array::from(vec![0]),
        Rc::new(StringArray::from(vec!["abc", "zzz"])),
    )?;
    let dictionary = crate::ColumnarValue::Array(Rc::new(dictionary));
    let found =
        crate::call(&replace, vec![dictionary.clone(), scalar(text("a")), scalar(text("x"))], 1)?;
    assert_eq!(unwrapped(crate::rows(&found).remove(0)), text("xbc"));
    // With a pattern per row the dictionary is read as its values.
    let found =
        crate::call(&replace, vec![dictionary, array(vec![text("a")]), scalar(text("x"))], 1)?;
    assert_eq!(unwrapped(crate::rows(&found).remove(0)), text("xbc"));
    let one = ScalarValue::Dictionary(Box::new(DataType::Int32), Box::new(text("abc")));
    let found =
        crate::invoke(&replace, vec![scalar(one), scalar(text("a")), scalar(text("x"))], 1)?;
    let crate::ColumnarValue::Scalar(found) = found else { panic!("a scalar") };
    assert_eq!(unwrapped(found), text("xbc"));
    let coerced = regex::regexpreplace::RegexpReplaceFunc::new().coerce_types(&[
        DataType::Dictionary(Box::new(DataType::Int32), Box::new(DataType::Int64)),
        DataType::Utf8,
        DataType::Utf8,
    ])?;
    assert_eq!(coerced, vec![DataType::Utf8View; 3]);
    Ok(())
}
