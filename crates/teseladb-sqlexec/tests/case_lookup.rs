//! A CASE over a value whose branches are all constants (025 T043, T212): for every kind of text and bytes, plain
//! or under a dictionary of any key, each row takes the first branch its value equals, a null WHEN never matches,
//! and a row that matches none takes the ELSE or a null — as the original's CASE answers, by its lookup table.

use std::rc::Rc;

use teseladb_columns::array::RecordBatch;
use teseladb_columns::datatypes::{DataType, Field, Schema};
use teseladb_sqlexec::physical_expr::PhysicalExpr;
use teseladb_sqlexec::physical_expr::expressions::{case, col, lit};
use teseladb_sqlplan::common::ScalarValue;

type Make = fn(&str) -> ScalarValue;

fn utf8(s: &str) -> ScalarValue {
    ScalarValue::Utf8(Some(s.into()))
}

/// The kinds a CASE looks values up in, each as a maker of a value from a one-letter text.
fn kinds() -> Vec<(&'static str, Make, DataType)> {
    fn dict(key: DataType, value: ScalarValue) -> ScalarValue {
        ScalarValue::Dictionary(Box::new(key), Box::new(value))
    }
    vec![
        ("Utf8", utf8, DataType::Utf8),
        ("LargeUtf8", |s| ScalarValue::LargeUtf8(Some(s.into())), DataType::LargeUtf8),
        ("Utf8View", |s| ScalarValue::Utf8View(Some(s.into())), DataType::Utf8View),
        ("Binary", |s| ScalarValue::Binary(Some(s.as_bytes().to_vec())), DataType::Binary),
        (
            "LargeBinary",
            |s| ScalarValue::LargeBinary(Some(s.as_bytes().to_vec())),
            DataType::LargeBinary,
        ),
        (
            "BinaryView",
            |s| ScalarValue::BinaryView(Some(s.as_bytes().to_vec())),
            DataType::BinaryView,
        ),
        (
            "FixedSizeBinary",
            |s| ScalarValue::FixedSizeBinary(1, Some(s.as_bytes().to_vec())),
            DataType::FixedSizeBinary(1),
        ),
        ("Dict<Int8, Utf8>", |s| dict(DataType::Int8, utf8(s)), DataType::Int8),
        (
            "Dict<Int16, LargeUtf8>",
            |s| dict(DataType::Int16, ScalarValue::LargeUtf8(Some(s.into()))),
            DataType::Int16,
        ),
        (
            "Dict<Int32, Utf8View>",
            |s| dict(DataType::Int32, ScalarValue::Utf8View(Some(s.into()))),
            DataType::Int32,
        ),
        (
            "Dict<Int64, Binary>",
            |s| dict(DataType::Int64, ScalarValue::Binary(Some(s.as_bytes().to_vec()))),
            DataType::Int64,
        ),
        (
            "Dict<UInt8, LargeBinary>",
            |s| dict(DataType::UInt8, ScalarValue::LargeBinary(Some(s.as_bytes().to_vec()))),
            DataType::UInt8,
        ),
        (
            "Dict<UInt16, BinaryView>",
            |s| dict(DataType::UInt16, ScalarValue::BinaryView(Some(s.as_bytes().to_vec()))),
            DataType::UInt16,
        ),
        (
            "Dict<UInt32, FixedSizeBinary>",
            |s| {
                dict(DataType::UInt32, ScalarValue::FixedSizeBinary(1, Some(s.as_bytes().to_vec())))
            },
            DataType::UInt32,
        ),
    ]
}

/// The rows of a column of a kind: a, b, c, a null and a again.
fn column(make: Make) -> RecordBatch {
    let null = make("a").data_type();
    let values = vec![
        make("a"),
        make("b"),
        make("c"),
        ScalarValue::try_from(&null).expect("a null"),
        make("a"),
    ];
    let array = ScalarValue::iter_to_array(values).expect("a column");
    let schema = Schema::new(vec![Field::new("v", array.data_type().clone(), true)]);
    RecordBatch::try_new(Rc::new(schema), vec![array]).expect("a batch")
}

fn ints(expr: &Rc<dyn PhysicalExpr>, batch: &RecordBatch) -> Vec<Option<i32>> {
    let array =
        expr.evaluate(batch).expect("evaluated").into_array(batch.num_rows()).expect("an array");
    (0..array.len())
        .map(|i| match ScalarValue::try_from_array(&array, i).expect("a value") {
            ScalarValue::Int32(v) => v,
            other => panic!("{other:?}"),
        })
        .collect()
}

#[test]
fn each_row_takes_the_first_branch_its_value_equals() {
    for (name, make, kind) in kinds() {
        let batch = column(make);
        // The column is of the kind named: the type itself, or the key of its dictionary.
        match batch.column(0).data_type() {
            DataType::Dictionary(key, _) => assert_eq!(key.as_ref(), &kind, "{name}"),
            other => assert_eq!(other, &kind, "{name}"),
        }
        let schema = batch.schema();
        let value = col("v", &schema).expect("the column");
        let null_when = ScalarValue::try_from(&make("a").data_type()).expect("a null");
        let branches = vec![
            (lit(make("a")), lit(1i32)),
            (lit(make("b")), lit(2i32)),
            (lit(null_when), lit(9i32)),
            (lit(make("a")), lit(3i32)),
        ];
        let with_else =
            case(Some(Rc::clone(&value)), branches.clone(), Some(lit(0i32))).expect("a case");
        assert_eq!(
            ints(&with_else, &batch),
            [Some(1), Some(2), Some(0), Some(0), Some(1)],
            "{name}"
        );
        let without = case(Some(value), branches, None).expect("a case");
        assert_eq!(ints(&without, &batch), [Some(1), Some(2), None, None, Some(1)], "{name}");
    }
}

#[test]
fn a_case_of_booleans_and_numbers_looks_its_values_up_too() {
    let schema = Schema::new(vec![
        Field::new("b", DataType::Boolean, true),
        Field::new("n", DataType::Int64, true),
    ]);
    let batch = RecordBatch::try_new(
        Rc::new(schema.clone()),
        vec![
            ScalarValue::iter_to_array([Some(true), Some(false), None].map(ScalarValue::Boolean))
                .expect("b"),
            ScalarValue::iter_to_array([Some(7i64), Some(8), None].map(ScalarValue::Int64))
                .expect("n"),
        ],
    )
    .expect("a batch");
    let flags = case(
        Some(col("b", &schema).expect("b")),
        vec![(lit(false), lit(1i32)), (lit(true), lit(2i32)), (lit(false), lit(3i32))],
        Some(lit(0i32)),
    )
    .expect("a case");
    assert_eq!(ints(&flags, &batch), [Some(2), Some(1), Some(0)]);
    let numbers = case(
        Some(col("n", &schema).expect("n")),
        vec![
            (lit(8i64), lit(1i32)),
            (lit(7i64), lit(2i32)),
            (lit(ScalarValue::Int64(None)), lit(5i32)),
        ],
        None,
    )
    .expect("a case");
    assert_eq!(ints(&numbers, &batch), [Some(2), Some(1), None]);
    // Branches of only nulls are not looked up and still match nothing.
    let nulls = case(
        Some(col("n", &schema).expect("n")),
        vec![
            (lit(ScalarValue::Int64(None)), lit(1i32)),
            (lit(ScalarValue::Int64(None)), lit(2i32)),
        ],
        Some(lit(0i32)),
    )
    .expect("a case");
    assert_eq!(ints(&nulls, &batch), [Some(0), Some(0), Some(0)]);
}
