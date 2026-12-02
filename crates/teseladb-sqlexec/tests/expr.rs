//! The evaluation of physical expressions (025 FR-029, FR-031) over batches of 1,024 rows, as a reactor makes them,
//! and of 8,192, as a fold thread makes them. The tests of the original come with the module, inside it; these check
//! that a filter and a projection over whole batches of both sizes give what a row-by-row oracle gives.

mod common;

use std::rc::Rc;

use common::*;
use teseladb_columns::array::{Array, AsArray, BooleanArray, Int64Array};
use teseladb_columns::datatypes::Schema;
use teseladb_sqlexec::physical_expr::PhysicalExpr;
use teseladb_sqlexec::physical_expr::expressions::{binary, col, like, lit};
use teseladb_sqlplan::expr::Operator;

/// `n * 3 + 1 > 100 AND (s LIKE '1%' OR k = 0)` over [`numbers_schema`].
fn predicate(schema: &Schema) -> Rc<dyn PhysicalExpr> {
    let n = col("n", schema).expect("n");
    let times = binary(n, Operator::Multiply, lit(3i64), schema).expect("n * 3");
    let plus = binary(times, Operator::Plus, lit(1i64), schema).expect("+ 1");
    let over = binary(plus, Operator::Gt, lit(100i64), schema).expect("> 100");
    let starts = like(false, false, col("s", schema).expect("s"), lit("1%"), schema).expect("LIKE");
    let zero =
        binary(col("k", schema).expect("k"), Operator::Eq, lit(0i64), schema).expect("k = 0");
    let either = binary(starts, Operator::Or, zero, schema).expect("OR");
    binary(over, Operator::And, either, schema).expect("AND")
}

fn oracle(n: i64) -> bool {
    n * 3 + 1 > 100 && (n.to_string().starts_with('1') || n % 7 == 0)
}

fn evaluate_in_batches_of(rows: i64) {
    let schema = numbers_schema();
    let predicate = predicate(&schema);
    for batch in numbers(3 * rows + 17, rows) {
        let result = predicate
            .evaluate(&batch)
            .expect("evaluates")
            .into_array(batch.num_rows())
            .expect("an array");
        let result = result.as_any().downcast_ref::<BooleanArray>().expect("booleans");
        let n = batch.column(0).as_primitive::<teseladb_columns::datatypes::Int64Type>();
        assert_eq!(result.len(), batch.num_rows());
        for i in 0..batch.num_rows() {
            assert_eq!(result.value(i), oracle(n.value(i)), "row {}", n.value(i));
        }
    }
}

#[test]
fn a_predicate_over_batches_of_a_reactor_gives_what_the_oracle_gives() {
    evaluate_in_batches_of(1024);
}

#[test]
fn a_predicate_over_batches_of_a_fold_thread_gives_what_the_oracle_gives() {
    evaluate_in_batches_of(8192);
}

#[test]
fn a_projection_computes_each_row_of_a_batch_of_either_size() {
    let schema = numbers_schema();
    let expr = binary(
        col("n", &schema).expect("n"),
        Operator::Minus,
        col("k", &schema).expect("k"),
        &schema,
    )
    .expect("n - k");
    for rows in [1024, 8192] {
        for batch in numbers(2 * rows, rows) {
            let out = expr
                .evaluate(&batch)
                .expect("evaluates")
                .into_array(batch.num_rows())
                .expect("an array");
            let out = out.as_any().downcast_ref::<Int64Array>().expect("Int64");
            let n = batch.column(0).as_primitive::<teseladb_columns::datatypes::Int64Type>();
            assert!((0..batch.num_rows()).all(|i| out.value(i) == n.value(i) - n.value(i) % 7));
        }
    }
}

#[test]
fn not_similar_to_without_case_keeps_the_rows_that_do_not_match() {
    use teseladb_columns::array::StringArray;
    use teseladb_columns::datatypes::{DataType, Field};
    use teseladb_sqlexec::physical_expr::expressions::similar_to;
    let schema = Schema::new(vec![Field::new("s", DataType::Utf8, true)]);
    let batch = teseladb_columns::record_batch::RecordBatch::try_new(
        Rc::new(schema.clone()),
        vec![Rc::new(StringArray::from(vec![Some("abc"), Some("xyz"), None]))],
    )
    .expect("a batch");
    let pattern = lit(teseladb_sqlplan::common::ScalarValue::Utf8(Some("A%".to_string())));
    let not_similar =
        similar_to(true, true, col("s", &schema).expect("s"), pattern).expect("NOT SIMILAR TO");
    let out = not_similar.evaluate(&batch).expect("evaluates").into_array(3).expect("an array");
    let out = out.as_any().downcast_ref::<BooleanArray>().expect("booleans");
    assert_eq!(out.iter().collect::<Vec<_>>(), vec![Some(false), Some(true), None]);
}

#[test]
fn a_null_in_a_comparison_gives_a_null_and_not_false() {
    let schema = Schema::new(vec![teseladb_columns::datatypes::Field::new(
        "x",
        teseladb_columns::datatypes::DataType::Int64,
        true,
    )]);
    let batch = teseladb_columns::record_batch::RecordBatch::try_new(
        Rc::new(schema.clone()),
        vec![Rc::new(Int64Array::from(vec![Some(1), None, Some(3)]))],
    )
    .expect("a batch");
    let gt =
        binary(col("x", &schema).expect("x"), Operator::Gt, lit(2i64), &schema).expect("x > 2");
    let out = gt.evaluate(&batch).expect("evaluates").into_array(3).expect("an array");
    let out = out.as_any().downcast_ref::<BooleanArray>().expect("booleans");
    assert_eq!(out.iter().collect::<Vec<_>>(), vec![Some(false), None, Some(true)]);
}

#[test]
#[expect(deprecated, reason = "the statistics of expressions are the original's deprecated ones")]
fn the_statistics_of_an_operation_without_a_rule_of_its_own_are_only_summaries() {
    use teseladb_columns::datatypes::{DataType, Field};
    use teseladb_sqlplan::common::ScalarValue;
    use teseladb_sqlplan::expr_common::interval_arithmetic::Interval;
    use teseladb_sqlplan::expr_common::statistics::Distribution;

    let schema = Schema::new(vec![
        Field::new("a", DataType::Float64, true),
        Field::new("b", DataType::Float64, true),
        Field::new("i", DataType::Int64, true),
        Field::new("j", DataType::Int64, true),
    ]);
    let float = |v: f64| ScalarValue::Float64(Some(v));
    let gaussian = Distribution::new_gaussian(float(1.0), float(2.0)).expect("a gaussian");
    let product = binary(
        col("a", &schema).expect("a"),
        Operator::Multiply,
        col("b", &schema).expect("b"),
        &schema,
    )
    .expect("a * b");
    // The product of two gaussians is not a gaussian: only its moments remain.
    let statistics = product.evaluate_statistics(&[&gaussian, &gaussian]).expect("statistics");
    assert!(matches!(statistics, Distribution::Generic(_)), "{statistics:?}");
    let ints = |lower: i64, upper: i64| {
        Distribution::new_uniform(
            Interval::try_new(ScalarValue::Int64(Some(lower)), ScalarValue::Int64(Some(upper)))
                .expect("an interval"),
        )
        .expect("a uniform")
    };
    let bits = binary(
        col("i", &schema).expect("i"),
        Operator::BitwiseAnd,
        col("j", &schema).expect("j"),
        &schema,
    )
    .expect("i & j");
    let statistics = bits.evaluate_statistics(&[&ints(1, 4), &ints(2, 8)]);
    assert!(matches!(statistics, Ok(Distribution::Generic(_)) | Err(_)), "{statistics:?}");
}
