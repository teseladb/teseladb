//! The contract of a step (025 FR-027, `contracts/operator-api.md`): every operator gives the same batches with a
//! budget of one unit and with no limit, and no step processes more rows or bytes than its budget pays for, but the
//! one row a step always lets through.

mod common;

use common::*;
use teseladb_sqlexec::budget::Budget;
use teseladb_sqlexec::driver::{Driver, Node};
use teseladb_sqlexec::operator::Operator;
use teseladb_sqlexec::source::BatchSource;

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

#[test]
fn an_operator_says_its_name_and_its_inputs() {
    let source = BatchSource::new(numbers_schema(), Vec::new());
    assert_eq!((source.name(), source.inputs()), ("BatchSource", 0));
    assert_eq!(source.schema(), numbers_schema());
}
