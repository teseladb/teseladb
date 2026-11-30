//! Comparisons of columns and scalars (`physical_common::datum`): every comparison operator over every
//! shape of its operands, `+0.0` equal to `-0.0`, lists compared element by element with SQL's nulls,
//! and the refusals for an operator that does not compare or for two nested types that differ.

use std::rc::Rc;

use teseladb_columns::array::{ArrayRef, BooleanArray, Float64Array, Int32Array, ListArray};
use teseladb_columns::array::{StringArray, as_boolean_array};
use teseladb_columns::datatypes::{Float64Type, Int32Type};
use teseladb_sqlplan::common::ScalarValue;
use teseladb_sqlplan::expr_common::columnar_value::ColumnarValue;
use teseladb_sqlplan::expr_common::operator::Operator;
use teseladb_sqlplan::physical_common::datum::{
    apply_cmp, apply_cmp_for_nested, compare_op_for_nested, compare_with_eq,
};

fn array(values: &[Option<i32>]) -> ColumnarValue {
    ColumnarValue::Array(Rc::new(Int32Array::from(values.to_vec())) as ArrayRef)
}

fn scalar(value: Option<i32>) -> ColumnarValue {
    ColumnarValue::Scalar(ScalarValue::Int32(value))
}

fn bools(value: ColumnarValue) -> Vec<Option<bool>> {
    match value {
        ColumnarValue::Array(a) => as_boolean_array(a.as_ref()).iter().collect(),
        ColumnarValue::Scalar(ScalarValue::Boolean(b)) => vec![b],
        other => panic!("not a boolean: {other:?}"),
    }
}

const COMPARISONS: [(Operator, [Option<bool>; 3]); 8] = [
    // 1 op 2, 2 op 2, NULL op 2
    (Operator::Eq, [Some(false), Some(true), None]),
    (Operator::NotEq, [Some(true), Some(false), None]),
    (Operator::Lt, [Some(true), Some(false), None]),
    (Operator::LtEq, [Some(true), Some(true), None]),
    (Operator::Gt, [Some(false), Some(false), None]),
    (Operator::GtEq, [Some(false), Some(true), None]),
    (Operator::IsDistinctFrom, [Some(true), Some(false), Some(true)]),
    (Operator::IsNotDistinctFrom, [Some(false), Some(true), Some(false)]),
];

#[test]
fn each_comparison_answers_the_same_for_columns_and_scalars() {
    let left = [Some(1), Some(2), None];
    for (op, expected) in COMPARISONS {
        let both = apply_cmp(op, &array(&left), &array(&[Some(2); 3])).unwrap();
        assert_eq!(bools(both), expected.to_vec(), "{op} column column");
        let right_scalar = apply_cmp(op, &array(&left), &scalar(Some(2))).unwrap();
        assert_eq!(bools(right_scalar), expected.to_vec(), "{op} column scalar");
        for (i, value) in left.iter().enumerate() {
            let left_scalar = apply_cmp(op, &scalar(*value), &array(&[Some(2)])).unwrap();
            assert_eq!(bools(left_scalar), vec![expected[i]], "{op} scalar column");
            let scalars = apply_cmp(op, &scalar(*value), &scalar(Some(2))).unwrap();
            assert_eq!(bools(scalars), vec![expected[i]], "{op} scalar scalar");
        }
    }
}

#[test]
fn positive_and_negative_zero_are_equal() {
    let zeros = ColumnarValue::Array(Rc::new(Float64Array::from(vec![0.0, -0.0])) as ArrayRef);
    let negative = ColumnarValue::Scalar(ScalarValue::Float64(Some(-0.0)));
    assert_eq!(bools(apply_cmp(Operator::Eq, &zeros, &negative).unwrap()), [Some(true); 2]);
    assert_eq!(bools(apply_cmp(Operator::Lt, &zeros, &negative).unwrap()), [Some(false); 2]);
}

#[test]
fn the_like_operators_match_patterns() {
    let texts = ColumnarValue::Array(Rc::new(StringArray::from(vec!["Abc", "xyz"])) as ArrayRef);
    let pattern = ColumnarValue::Scalar(ScalarValue::Utf8(Some("a%".into())));
    let cases = [
        (Operator::LikeMatch, [Some(false), Some(false)]),
        (Operator::ILikeMatch, [Some(true), Some(false)]),
        (Operator::NotLikeMatch, [Some(true), Some(true)]),
        (Operator::NotILikeMatch, [Some(false), Some(true)]),
    ];
    for (op, expected) in cases {
        assert_eq!(bools(apply_cmp(op, &texts, &pattern).unwrap()), expected.to_vec(), "{op}");
    }
}

#[test]
fn an_operator_that_does_not_compare_is_refused() {
    let error = apply_cmp(Operator::Plus, &array(&[Some(1)]), &scalar(Some(1))).unwrap_err();
    assert!(error.to_string().contains("Invalid compare operator"), "{error}");
}

fn lists(rows: Vec<Option<Vec<Option<i32>>>>) -> ListArray {
    ListArray::from_iter_primitive::<Int32Type, _, _>(rows)
}

fn list_column(rows: Vec<Option<Vec<Option<i32>>>>) -> ColumnarValue {
    ColumnarValue::Array(Rc::new(lists(rows)) as ArrayRef)
}

fn list_scalar(row: Option<Vec<Option<i32>>>) -> ColumnarValue {
    ColumnarValue::Scalar(ScalarValue::List(Rc::new(lists(vec![row]))))
}

#[test]
fn lists_compare_element_by_element_in_every_shape() {
    let left = || list_column(vec![Some(vec![Some(1)]), Some(vec![Some(2)]), None]);
    let two = || list_scalar(Some(vec![Some(2)]));
    for (op, expected) in COMPARISONS {
        let column_scalar = apply_cmp(op, &left(), &two()).unwrap();
        assert_eq!(bools(column_scalar), expected.to_vec(), "{op} column scalar");
        let columns = apply_cmp(op, &left(), &list_column(vec![Some(vec![Some(2)]); 3])).unwrap();
        assert_eq!(bools(columns), expected.to_vec(), "{op} column column");
        let scalars = apply_cmp(op, &list_scalar(Some(vec![Some(1)])), &two()).unwrap();
        assert_eq!(bools(scalars), vec![expected[0]], "{op} scalar scalar");
    }
    // A scalar on the left against a column: 2 op [1, 2].
    let right = list_column(vec![Some(vec![Some(1)]), Some(vec![Some(2)])]);
    assert_eq!(
        bools(apply_cmp(Operator::Gt, &two(), &right).unwrap()),
        vec![Some(true), Some(false)]
    );
}

#[test]
fn a_null_list_scalar_gives_null_unless_the_operator_is_distinct() {
    let column = list_column(vec![Some(vec![Some(1)]), None]);
    let null = list_scalar(None);
    assert_eq!(bools(apply_cmp(Operator::Eq, &column, &null).unwrap()), [None, None]);
    assert_eq!(bools(apply_cmp(Operator::Eq, &null, &column).unwrap()), [None, None]);
    let distinct = apply_cmp(Operator::IsDistinctFrom, &null, &column).unwrap();
    assert_eq!(bools(distinct), [Some(true), Some(false)]);
    let distinct = apply_cmp(Operator::IsDistinctFrom, &column, &null).unwrap();
    assert_eq!(bools(distinct), [Some(true), Some(false)]);
}

#[test]
fn a_list_scalar_keeps_the_nulls_of_the_column_it_is_compared_with() {
    let column = list_column(vec![Some(vec![Some(1)]), None]);
    let one = list_scalar(Some(vec![Some(1)]));
    assert_eq!(bools(apply_cmp(Operator::Eq, &one, &column).unwrap()), [Some(true), None]);
    assert_eq!(bools(apply_cmp(Operator::Eq, &column, &one).unwrap()), [Some(true), None]);
}

#[test]
fn lists_of_floats_take_negative_zero_as_zero() {
    let float_list = |v: f64| {
        Rc::new(ListArray::from_iter_primitive::<Float64Type, _, _>(vec![Some(vec![Some(v)])]))
            as ArrayRef
    };
    let answer =
        compare_op_for_nested(Operator::Eq, &float_list(0.0).as_ref(), &float_list(-0.0).as_ref())
            .unwrap();
    assert_eq!(answer, BooleanArray::from(vec![true]));
}

#[test]
fn nested_comparisons_refuse_other_operators_types_and_lengths() {
    let column = list_column(vec![Some(vec![Some(1)])]);
    let error = apply_cmp_for_nested(Operator::LikeMatch, &column, &column).unwrap_err();
    assert!(error.to_string().contains("invalid operator"), "{error}");
    let floats =
        ColumnarValue::Array(Rc::new(ListArray::from_iter_primitive::<Float64Type, _, _>(vec![
            Some(vec![Some(1.0)]),
        ])) as ArrayRef);
    assert!(apply_cmp_for_nested(Operator::Eq, &column, &floats).is_err());
    let one = lists(vec![Some(vec![Some(1)])]);
    let two = lists(vec![Some(vec![Some(1)]), Some(vec![Some(2)])]);
    let error = compare_op_for_nested(Operator::Eq, &one, &two).unwrap_err();
    assert!(error.to_string().contains("len mismatch"), "{error}");
}

#[test]
fn equality_takes_the_nested_or_the_flat_path() {
    let flat = Int32Array::from(vec![1, 2]);
    let flat_other = Int32Array::from(vec![1, 3]);
    assert_eq!(
        compare_with_eq(&flat, &flat_other, false).unwrap(),
        BooleanArray::from(vec![true, false])
    );
    let nested = lists(vec![Some(vec![Some(1)]), Some(vec![Some(2)])]);
    let nested_other = lists(vec![Some(vec![Some(1)]), Some(vec![Some(3)])]);
    let answer = compare_with_eq(&nested, &nested_other, true).unwrap();
    assert_eq!(answer, BooleanArray::from(vec![true, false]));
    assert_eq!(answer.len(), 2);
}
