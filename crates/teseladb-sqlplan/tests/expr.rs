//! What the expressions of the plan are made of (025 FR-009): operators, intervals of values, a value that is a
//! column or one value for every row, the signatures of functions and the types two sides of an operator meet at.

use std::rc::Rc;

use teseladb_columns::array::{ArrayRef, AsArray, Int32Array};
use teseladb_columns::datatypes::{DataType, Int32Type};
use teseladb_sqlplan::common::ScalarValue;
use teseladb_sqlplan::expr_common::columnar_value::ColumnarValue;
use teseladb_sqlplan::expr_common::interval_arithmetic::Interval;
use teseladb_sqlplan::expr_common::operator::Operator;
use teseladb_sqlplan::expr_common::signature::{Signature, TypeSignature, Volatility};
use teseladb_sqlplan::expr_common::type_coercion::binary::comparison_coercion;

#[test]
fn an_operator_has_its_opposite_its_mirror_and_its_text() {
    assert_eq!(Operator::Eq.negate(), Some(Operator::NotEq));
    assert_eq!(Operator::Lt.negate(), Some(Operator::GtEq));
    assert_eq!(Operator::Plus.negate(), None, "a sum has no opposite");
    assert_eq!(Operator::Lt.swap(), Some(Operator::Gt));
    assert_eq!(Operator::Eq.swap(), Some(Operator::Eq));
    assert_eq!(Operator::Minus.swap(), None, "a difference cannot be turned around");
    assert_eq!(
        (Operator::Plus.to_string(), Operator::NotEq.to_string(), Operator::And.to_string()),
        ("+".into(), "!=".into(), "AND".into())
    );
    assert!(Operator::Or.precedence() < Operator::And.precedence());
    assert!(Operator::And.precedence() < Operator::Eq.precedence());
    assert!(Operator::Plus.precedence() < Operator::Multiply.precedence());
    assert!(Operator::Divide.is_numerical_operators() && !Operator::Eq.is_numerical_operators());
}

fn between(lower: i64, upper: i64) -> Interval {
    Interval::make(Some(lower), Some(upper)).expect("a lower bound under the upper one")
}

#[test]
fn intervals_are_added_met_and_joined() {
    let (low, high) = (between(1, 5), between(3, 9));
    assert_eq!(low.add(&high).expect("one type"), between(4, 14));
    assert_eq!(high.sub(&low).expect("one type"), between(-2, 8));
    assert_eq!(low.intersect(&high).expect("one type"), Some(between(3, 5)));
    assert_eq!(low.intersect(between(7, 9)).expect("one type"), None, "they share no value");
    assert_eq!(low.union(&high).expect("one type"), between(1, 9));
    assert_eq!(
        (low.lower(), low.upper()),
        (&ScalarValue::Int64(Some(1)), &ScalarValue::Int64(Some(5)))
    );
    assert!(low.contains_value(ScalarValue::Int64(Some(5))).expect("one type"));
    assert!(!low.contains_value(ScalarValue::Int64(Some(6))).expect("one type"));
    assert_eq!(low.cardinality(), Some(5));
    assert!(
        Interval::make(Some(5_i64), Some(1_i64)).is_err(),
        "the bounds are the wrong way round"
    );
}

#[test]
fn an_interval_without_bounds_holds_every_value_of_its_type() {
    let all = Interval::make_unbounded(&DataType::Int64).expect("a type with an order");
    assert!(all.contains_value(ScalarValue::Int64(Some(i64::MIN))).expect("one type"));
    assert_eq!(all.intersect(between(2, 3)).expect("one type"), Some(between(2, 3)));
    assert_eq!(all.contains(between(2, 3)).expect("one type"), Interval::TRUE);
    assert_eq!(between(2, 3).contains(between(7, 8)).expect("one type"), Interval::FALSE);
    assert_eq!(between(2, 6).contains(between(5, 8)).expect("one type"), Interval::TRUE_OR_FALSE);
}

#[test]
fn a_value_for_every_row_becomes_a_column_of_as_many_rows() {
    let one = ColumnarValue::Scalar(ScalarValue::Int32(Some(7)));
    assert_eq!(one.data_type(), DataType::Int32);
    assert_eq!(one.to_array(3).expect("a number").as_primitive::<Int32Type>().values(), &[7, 7, 7]);
    let column: ArrayRef = Rc::new(Int32Array::from(vec![1, 2, 3]));
    let many = ColumnarValue::Array(Rc::clone(&column));
    assert!(
        Rc::ptr_eq(&many.to_array(3).expect("a column"), &column),
        "a column is given as it is"
    );
    let both = ColumnarValue::values_to_arrays(&[one, many]).expect("one length");
    assert_eq!((both[0].len(), both[1].len()), (3, 3));
    let wide =
        ColumnarValue::Array(column).cast_to(&DataType::Int64, None).expect("a wider number");
    assert_eq!(wide.data_type(), DataType::Int64);
}

#[test]
fn a_signature_says_which_arguments_a_function_takes_and_whether_it_always_answers_the_same() {
    let exact = Signature::exact(vec![DataType::Int32, DataType::Utf8], Volatility::Immutable);
    assert_eq!(exact.type_signature, TypeSignature::Exact(vec![DataType::Int32, DataType::Utf8]));
    assert_eq!(exact.volatility, Volatility::Immutable);
    let any = Signature::any(2, Volatility::Volatile);
    assert_eq!((any.type_signature, any.volatility), (TypeSignature::Any(2), Volatility::Volatile));
    assert!(
        Volatility::Immutable < Volatility::Stable && Volatility::Stable < Volatility::Volatile
    );
    let either =
        Signature::one_of(vec![TypeSignature::Any(1), TypeSignature::Any(2)], Volatility::Stable);
    assert!(
        matches!(either.type_signature, TypeSignature::OneOf(ref several) if several.len() == 2)
    );
}

#[test]
fn two_sides_of_a_comparison_meet_at_one_type() {
    assert_eq!(comparison_coercion(&DataType::Int32, &DataType::Int64), Some(DataType::Int64));
    assert_eq!(comparison_coercion(&DataType::Int32, &DataType::Float64), Some(DataType::Float64));
    assert_eq!(comparison_coercion(&DataType::Utf8, &DataType::Utf8), Some(DataType::Utf8));
    assert_eq!(
        comparison_coercion(&DataType::Boolean, &DataType::Date32),
        None,
        "a flag and a date have no common type"
    );
}

#[test]
fn an_expression_is_built_from_columns_and_values_and_reads_as_text() {
    use teseladb_sqlplan::expr::{Expr, col, lit};

    let wanted = col("a").gt(lit(5)).and(col("t.b").eq(lit("x")));
    assert_eq!(wanted.to_string(), "a > Int32(5) AND t.b = Utf8(\"x\")");
    assert_eq!(col("a").is_null().to_string(), "a IS NULL");
    assert_eq!((col("a") + lit(1_i64)).alias("next").to_string(), "a + Int64(1) AS next");
    assert_eq!(
        col("a").not_eq(lit(1)),
        col("a").not_eq(lit(1)),
        "two expressions are equal by what they are"
    );
    assert!(matches!(lit(true), Expr::Literal(..)) && matches!(col("a"), Expr::Column(_)));
    assert_eq!(col("a").sort(false, true).to_string(), "a DESC NULLS FIRST");
}

#[test]
fn an_expression_reads_as_sql_with_its_parentheses_and_its_optional_words() {
    use teseladb_sqlplan::expr::{binary_expr, col, lit, when};

    let sum = col("a") + col("b");
    assert_eq!((sum.clone() * col("c")).to_string(), "(a + b) * c");
    assert_eq!(col("a").between(lit(1), lit(2)).human_display().to_string(), "a BETWEEN 1 AND 2");
    assert_eq!(
        col("a").not_between(lit(1), lit(2)).human_display().to_string(),
        "a NOT BETWEEN 1 AND 2"
    );
    let case = when(col("a").gt(lit(1)), lit("big")).end().expect("a CASE");
    assert_eq!(case.human_display().to_string(), "CASE WHEN a > 1 THEN big END");
    assert_eq!(
        col("a").in_list(vec![lit(1), lit(2)], false).human_display().to_string(),
        "a IN 1, 2"
    );
    let arrow = binary_expr(col("a"), Operator::AtArrow, col("b"));
    // An operator that binds tighter needs no parentheses.
    assert_eq!(binary_expr(arrow, Operator::Eq, lit(true)).to_string(), "a @> b = Boolean(true)");
}

#[test]
fn a_column_of_dates_casts_to_timestamps_when_its_bounds_fit_and_a_column_of_another_length_is_refused()
 {
    use teseladb_columns::array::{Array, Date32Array};
    use teseladb_columns::datatypes::TimeUnit;
    let nanos = DataType::Timestamp(TimeUnit::Nanosecond, None);
    let days =
        ColumnarValue::Array(Rc::new(Date32Array::from(vec![Some(1), None, Some(3)])) as ArrayRef);
    let cast = days.cast_to(&nanos, None).expect("dates fit");
    assert_eq!(cast.data_type(), nanos);
    let nulls = ColumnarValue::Array(Rc::new(Date32Array::from(vec![None, None])) as ArrayRef);
    assert_eq!(nulls.cast_to(&nanos, None).expect("nulls fit").data_type(), nanos);
    let far = ColumnarValue::Array(Rc::new(Date32Array::from(vec![i32::MAX])) as ArrayRef);
    assert!(far.cast_to(&nanos, None).is_err(), "past the nanoseconds of a timestamp");
    let ints = ColumnarValue::Array(Rc::new(Int32Array::from(vec![1, 2])) as ArrayRef);
    assert!(ints.to_array_of_size(3).is_err());
    assert_eq!(ints.to_array_of_size(2).expect("two rows").len(), 2);
    assert!(format!("{ints}").contains('1'));
}

#[test]
fn aliases_order_by_their_expression_then_their_table_then_their_name() {
    use std::cmp::Ordering;
    use teseladb_sqlplan::expr::expr::Alias;
    use teseladb_sqlplan::expr::{Expr, col};

    let alias = |table: &str, name: &str| Expr::Alias(Alias::new(col("a"), Some(table), name));
    assert_eq!(alias("t1", "x").partial_cmp(&alias("t2", "x")), Some(Ordering::Less));
    assert_eq!(alias("t1", "x").partial_cmp(&alias("t1", "y")), Some(Ordering::Less));
    assert_eq!(alias("t1", "x").partial_cmp(&alias("t1", "x")), Some(Ordering::Equal));
}

/// A function that keeps the order of its arguments and may skip the ones after the first.
#[derive(Debug, PartialEq, Eq, Hash)]
struct Ordered {
    signature: Signature,
}

impl teseladb_sqlplan::expr::ScalarUDFImpl for Ordered {
    fn name(&self) -> &str {
        "ordered"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, _arg_types: &[DataType]) -> teseladb_sqlplan::common::Result<DataType> {
        Ok(DataType::Int32)
    }

    fn invoke_with_args(
        &self,
        args: teseladb_sqlplan::expr::ScalarFunctionArgs,
    ) -> teseladb_sqlplan::common::Result<ColumnarValue> {
        Ok(args.args[0].clone())
    }

    fn preserves_lex_ordering(
        &self,
        _inputs: &[teseladb_sqlplan::expr_common::sort_properties::ExprProperties],
    ) -> teseladb_sqlplan::common::Result<bool> {
        Ok(true)
    }

    fn short_circuits(&self) -> bool {
        true
    }
}

#[test]
fn a_function_that_keeps_the_order_of_its_arguments_gives_their_common_order() {
    use teseladb_columns::compute::SortOptions;
    use teseladb_sqlplan::expr::{ScalarUDF, col};
    use teseladb_sqlplan::expr_common::sort_properties::{ExprProperties, SortProperties};
    let udf =
        ScalarUDF::new_from_impl(Ordered { signature: Signature::any(2, Volatility::Immutable) });
    let ascending = SortProperties::Ordered(SortOptions::default());
    let with = |order| ExprProperties::new_unknown().with_order(order);
    assert_eq!(udf.output_ordering(&[]).expect("an order"), SortProperties::Singleton);
    assert_eq!(
        udf.output_ordering(&[with(ascending), with(ascending)]).expect("an order"),
        ascending
    );
    assert_eq!(
        udf.output_ordering(&[with(ascending), with(SortProperties::Unordered)]).expect("an order"),
        SortProperties::Unordered
    );
    // A function that short-circuits may not evaluate any of its arguments.
    let args = [col("a"), col("b")];
    let (eager, lazy) = udf.conditional_arguments(&args).expect("conditional");
    assert!(eager.is_empty());
    assert_eq!(lazy.len(), 2);
}
