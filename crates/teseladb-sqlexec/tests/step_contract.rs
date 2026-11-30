//! The contract of a step (025 FR-027, `contracts/operator-api.md`): every operator gives the same batches with a
//! budget of one unit and with no limit, and no step processes more rows or bytes than its budget pays for, but the
//! one row a step always lets through.

mod common;

use common::*;
use teseladb_sqlexec::budget::Budget;
use teseladb_sqlexec::driver::{Driver, Node};
use teseladb_sqlexec::operator::Operator;
use teseladb_sqlexec::source::BatchSource;

use std::rc::Rc;

use teseladb_columns::array::{ArrayRef, Int64Array, StringArray};
use teseladb_columns::datatypes::Schema;
use teseladb_columns::record_batch::RecordBatch;
use teseladb_sqlexec::error::{BSON_OBJECT_TOO_LARGE, code_of};
use teseladb_sqlexec::filter::Filter;
use teseladb_sqlexec::physical_expr::PhysicalExpr;
use teseladb_sqlexec::physical_expr::expressions::{binary, col, like, lit};
use teseladb_sqlexec::project::Projection;
use teseladb_sqlplan::expr::Operator as Op;

#[test]
fn a_source_gives_the_same_batches_under_any_budget() {
    let batches = numbers(10_000, 1024);
    assert_contract("source", || {
        Node::leaf(Box::new(BatchSource::new(numbers_schema(), batches.clone())))
    });
}

#[test]
fn a_step_with_one_unit_charges_at_most_one_row_and_still_advances() {
    let env = env();
    let mut root = Node::leaf(Box::new(BatchSource::new(numbers_schema(), numbers(100, 10))));
    let mut driver = Driver::with_units(&env, 1);
    let out = driver.run(&mut root).expect("the run ends");
    assert_eq!(rows(&out), 100);
    assert_eq!(driver.stats.over_budget, 0);
    assert!(driver.stats.most_units <= 1, "{:?}", driver.stats);
}

#[test]
fn a_budget_of_varying_size_gives_the_same_batches() {
    let env = env();
    let make = || Node::leaf(Box::new(BatchSource::new(numbers_schema(), numbers(3000, 700))));
    let expected = Driver::new(&env, Budget::unlimited).run(&mut make()).expect("unlimited");
    let mut sizes = [1u64, 3, 50, 2, 1000, 7].into_iter().cycle();
    let varied = Driver::new(&env, move || Budget::new(sizes.next().unwrap_or(1)))
        .run(&mut make())
        .expect("varied");
    assert_eq!(expected, varied);
}

fn over(schema: &Schema, limit: i64) -> Rc<dyn PhysicalExpr> {
    binary(col("n", schema).expect("n"), Op::Gt, lit(limit), schema).expect("n > limit")
}

fn filtered(batches: Vec<RecordBatch>, limit: i64) -> Node {
    let schema = numbers_schema();
    let source = Node::leaf(Box::new(BatchSource::new(schema.clone(), batches)));
    Node::new(Box::new(Filter::new(over(&schema, limit), schema)), vec![source])
}

#[test]
fn a_filter_gives_the_same_batches_under_any_budget() {
    let batches = numbers(10_000, 1000);
    assert_contract("filter", || filtered(batches.clone(), 2_500));
    let (out, _) = run_with(&env(), &mut filtered(batches, 2_500), Some(1));
    assert_eq!(ints(&out, 0), (2_501..10_000).map(Some).collect::<Vec<_>>());
    assert!(
        out.iter().rev().skip(1).all(|batch| batch.num_rows() == 1024),
        "full batches but the last"
    );
}

#[test]
fn a_projection_gives_the_same_batches_under_any_budget() {
    let batches = numbers(5_000, 999);
    let make = || {
        let schema = numbers_schema();
        let source = Node::leaf(Box::new(BatchSource::new(schema.clone(), batches.clone())));
        let doubled =
            binary(col("n", &schema).expect("n"), Op::Multiply, lit(2i64), &schema).expect("n * 2");
        let exprs =
            vec![(doubled, "twice".to_owned()), (col("s", &schema).expect("s"), "text".to_owned())];
        Node::new(
            Box::new(Projection::try_new(exprs, &schema).expect("a projection")),
            vec![source],
        )
    };
    assert_contract("projection", make);
    let (out, _) = run_with(&env(), &mut make(), Some(5));
    assert_eq!(ints(&out, 0), (0..5_000).map(|n| Some(2 * n)).collect::<Vec<_>>());
}

/// A batch of `rows` rows whose `s` holds a string of `bytes` bytes.
fn long_strings(rows: usize, bytes: usize) -> RecordBatch {
    let long = "x".repeat(bytes);
    let n: ArrayRef = Rc::new(Int64Array::from_iter_values(0..rows as i64));
    let k: ArrayRef = Rc::new(Int64Array::from_iter_values(0..rows as i64));
    let s: ArrayRef = Rc::new(StringArray::from_iter_values((0..rows).map(|_| long.as_str())));
    RecordBatch::try_new(numbers_schema(), vec![n, k, s]).expect("a batch")
}

#[test]
fn a_pattern_over_a_string_of_16_mib_yields_within_its_step() {
    let schema = numbers_schema();
    let pattern =
        like(false, false, col("s", &schema).expect("s"), lit("%z%"), &schema).expect("LIKE");
    let source =
        Node::leaf(Box::new(BatchSource::new(schema.clone(), vec![long_strings(4, 16 << 20)])));
    let mut root = Node::new(Box::new(Filter::new(pattern, schema)), vec![source]);
    let env = env();
    let mut driver = Driver::with_units(&env, 10_000);
    let out = driver.run(&mut root).expect("the run ends");
    assert_eq!(rows(&out), 0);
    // Each string costs far more than the budget: each step matches one of them and yields.
    assert_eq!(driver.stats.most_rows, 1, "{:?}", driver.stats);
    assert!(driver.stats.yields >= 3, "{:?}", driver.stats);
}

#[test]
fn a_value_over_16_mib_ends_the_statement_with_bson_object_too_large() {
    let schema = numbers_schema();
    let source = Node::leaf(Box::new(BatchSource::new(
        schema.clone(),
        vec![long_strings(1, (16 << 20) + 1)],
    )));
    let exprs = vec![(col("s", &schema).expect("s"), "s".to_owned())];
    let mut root = Node::new(
        Box::new(Projection::try_new(exprs, &schema).expect("a projection")),
        vec![source],
    );
    let env = env();
    let error = Driver::with_units(&env, 100).run(&mut root).expect_err("the value is too large");
    assert_eq!(code_of(&error), Some(BSON_OBJECT_TOO_LARGE), "{error}");
}

#[test]
fn an_operator_says_its_name_and_its_inputs() {
    let source = BatchSource::new(numbers_schema(), Vec::new());
    assert_eq!((source.name(), source.inputs()), ("BatchSource", 0));
    assert_eq!(source.schema(), numbers_schema());
}
