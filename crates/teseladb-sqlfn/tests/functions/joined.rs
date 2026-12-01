//! concat_ws over texts and bytes (025 T043, T212): constants and columns of every kind of bytes join their values
//! with the separator and skip nulls, a null separator makes the result null, and the simplification of a call
//! folds constants, drops nulls and keeps the separator's kind — as the original joins and simplifies.

use teseladb_sqlfn::scalar::string;
use teseladb_sqlplan::common::ScalarValue;
use teseladb_sqlplan::expr::simplify::{ExprSimplifyResult, SimplifyContext};
use teseladb_sqlplan::expr::{Expr, col, lit};

use crate::{array, assert_error, call, rows, scalar};

type Maker = fn(Option<&str>) -> ScalarValue;

fn bytes_kinds() -> [(&'static str, Maker); 3] {
    [
        ("Binary", |v| ScalarValue::Binary(v.map(|s| s.as_bytes().to_vec()))),
        ("LargeBinary", |v| ScalarValue::LargeBinary(v.map(|s| s.as_bytes().to_vec()))),
        ("BinaryView", |v| ScalarValue::BinaryView(v.map(|s| s.as_bytes().to_vec()))),
    ]
}

#[test]
fn constants_of_bytes_join_with_the_separator_and_skip_nulls() {
    let concat_ws = string::concat_ws();
    for (name, make) in bytes_kinds() {
        let got = rows(
            &call(
                &concat_ws,
                vec![
                    scalar(make(Some("-"))),
                    scalar(make(Some("ab"))),
                    scalar(make(None)),
                    scalar(make(Some("c"))),
                ],
                1,
            )
            .expect("joined"),
        );
        assert_eq!(got, [make(Some("ab-c"))], "{name}");
        let null = rows(
            &call(&concat_ws, vec![scalar(make(None)), scalar(make(Some("a")))], 1).expect("null"),
        );
        assert_eq!(null, [make(None)], "{name}");
    }
    // Fixed-size bytes are joined as plain bytes.
    let fixed = |v: &str| ScalarValue::FixedSizeBinary(v.len() as i32, Some(v.as_bytes().to_vec()));
    let got = rows(
        &call(
            &concat_ws,
            vec![
                scalar(ScalarValue::Binary(Some(b"+".to_vec()))),
                scalar(fixed("xy")),
                scalar(fixed("z")),
            ],
            1,
        )
        .expect("joined"),
    );
    assert_eq!(got, [ScalarValue::Binary(Some(b"xy+z".to_vec()))]);
}

#[test]
fn columns_of_bytes_join_row_by_row() {
    let concat_ws = string::concat_ws();
    for (name, make) in bytes_kinds() {
        let separators = array(vec![make(Some(",")), make(None), make(Some(""))]);
        let first = array(vec![make(Some("a")), make(Some("b")), make(None)]);
        let got = rows(
            &call(&concat_ws, vec![separators, first, scalar(make(Some("z")))], 3).expect("joined"),
        );
        assert_eq!(got, [make(Some("a,z")), make(None), make(Some("z"))], "{name}");
        // A null constant separator makes every row null.
        let got = call(&concat_ws, vec![scalar(make(None)), array(vec![make(Some("a"))])], 1)
            .expect("null");
        assert_eq!(rows(&got), [make(None)], "{name}");
    }
}

#[test]
fn texts_join_in_the_kind_of_the_result_and_one_argument_is_refused() {
    let concat_ws = string::concat_ws();
    let kinds: [(&str, Maker); 3] = [
        ("Utf8", |v| ScalarValue::Utf8(v.map(str::to_string))),
        ("LargeUtf8", |v| ScalarValue::LargeUtf8(v.map(str::to_string))),
        ("Utf8View", |v| ScalarValue::Utf8View(v.map(str::to_string))),
    ];
    for (name, make) in kinds {
        let got = rows(
            &call(
                &concat_ws,
                vec![
                    scalar(make(Some("/"))),
                    scalar(make(Some("a"))),
                    scalar(make(None)),
                    scalar(make(Some("b"))),
                ],
                1,
            )
            .expect("joined"),
        );
        assert_eq!(got, [make(Some("a/b"))], "{name}");
        let null = rows(
            &call(&concat_ws, vec![scalar(make(None)), scalar(make(Some("a")))], 1).expect("null"),
        );
        assert_eq!(null, [make(None)], "{name}");
    }
    assert_error(
        call(&concat_ws, vec![scalar(ScalarValue::from(","))], 1),
        "It requires at least 2",
    );
}

fn simplified(args: Vec<Expr>) -> ExprSimplifyResult {
    string::concat_ws().simplify(args, &SimplifyContext::builder().build()).expect("simplified")
}

#[test]
fn the_simplification_folds_constants_and_keeps_the_kind_of_the_separator() {
    let s = |v: &str| lit(ScalarValue::LargeUtf8(Some(v.to_string())));
    // Contiguous constants fold into one, nulls are dropped, columns stay in place.
    let ExprSimplifyResult::Simplified(Expr::ScalarFunction(folded)) = simplified(vec![
        s("-"),
        s("a"),
        lit(ScalarValue::LargeUtf8(None)),
        s("b"),
        col("c"),
        s("d"),
    ]) else {
        panic!("not folded")
    };
    assert_eq!(folded.args, [s("-"), s("a-b"), col("c"), s("d")]);

    let view = |v: Option<&str>| lit(ScalarValue::Utf8View(v.map(str::to_string)));
    match simplified(vec![view(None), col("c")]) {
        ExprSimplifyResult::Simplified(Expr::Literal(ScalarValue::Utf8View(None), _)) => {}
        other => panic!("{other:?}"),
    }
    match simplified(vec![s("x"), col("c")]) {
        ExprSimplifyResult::Simplified(Expr::ScalarFunction(f)) => {
            assert_eq!(f.args, [s("x"), col("c")])
        }
        other => panic!("{other:?}"),
    }
    // A separator of bytes keeps the call and drops the null arguments.
    let binary = lit(ScalarValue::Binary(Some(vec![1])));
    match simplified(vec![binary.clone(), lit(ScalarValue::Binary(None)), col("c")]) {
        ExprSimplifyResult::Original(args) => assert_eq!(args, [binary, col("c")]),
        other => panic!("{other:?}"),
    }
    // A column separator keeps the call without the null arguments.
    match simplified(vec![col("sep"), lit(ScalarValue::Utf8(None)), col("c")]) {
        ExprSimplifyResult::Original(args) => assert_eq!(args, [col("sep"), col("c")]),
        other => panic!("{other:?}"),
    }
    // A constant of another kind should have been cast before.
    let error = string::concat_ws()
        .simplify(vec![lit(1i32), col("c")], &SimplifyContext::builder().build())
        .expect_err("not a text");
    assert!(error.to_string().contains("should be casted to string type"), "{error}");
    let error = string::concat_ws()
        .simplify(vec![lit(","), lit(1i32)], &SimplifyContext::builder().build())
        .expect_err("not a text");
    assert!(error.to_string().contains("should be casted to string type"), "{error}");
}
