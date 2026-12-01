//! The functions of regular expressions with each argument constant or one per row.

use std::rc::Rc;

use teseladb_columns::array::{ArrayRef, AsArray, Int64Array};
use teseladb_columns::datatypes::{DataType, Int64Type};
use teseladb_sqlfn::scalar::regex;
use teseladb_sqlfn::scalar::regex::regexpcount::regexp_count_func;
use teseladb_sqlplan::common::{Result, ScalarValue};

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
