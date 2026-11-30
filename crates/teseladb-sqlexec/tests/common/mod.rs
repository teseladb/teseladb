//! What the tests of the operators share: batches, an environment and the check of the contract of a step.
#![allow(dead_code)]

pub mod aggregates;

use std::rc::Rc;

use teseladb_columns::account::MemoryAccount;
use teseladb_columns::array::{ArrayRef, Int64Array, StringArray};
use teseladb_columns::compute::concat_batches;
use teseladb_columns::datatypes::{DataType, Field, Schema, SchemaRef};
use teseladb_columns::record_batch::RecordBatch;
use teseladb_sqlexec::budget::Budget;
use teseladb_sqlexec::driver::{Driver, Node, StepStats};
use teseladb_sqlexec::operator::{Batch, StatementEnv};

/// The environment of a statement with a large account, batches of 1,024 rows and a fixed seed.
pub fn env() -> StatementEnv {
    StatementEnv::new(1_700_000_000_000_000, 42, MemoryAccount::new(1 << 34))
}

/// The schema of [`numbers`]: `n` and `k = n % 7` as Int64, and `s`, the text of `n`.
pub fn numbers_schema() -> SchemaRef {
    Rc::new(Schema::new(vec![
        Field::new("n", DataType::Int64, false),
        Field::new("k", DataType::Int64, false),
        Field::new("s", DataType::Utf8, false),
    ]))
}

/// The numbers from 0 to `count`, in batches of `per_batch` rows.
pub fn numbers(count: i64, per_batch: i64) -> Vec<RecordBatch> {
    (0..count)
        .step_by(per_batch as usize)
        .map(|start| {
            let end = (start + per_batch).min(count);
            let n: ArrayRef = Rc::new(Int64Array::from_iter_values(start..end));
            let k: ArrayRef = Rc::new(Int64Array::from_iter_values((start..end).map(|v| v % 7)));
            let s: ArrayRef =
                Rc::new(StringArray::from_iter_values((start..end).map(|v| v.to_string())));
            RecordBatch::try_new(numbers_schema(), vec![n, k, s]).expect("a batch")
        })
        .collect()
}

/// The rows of `batches`.
pub fn rows(batches: &[Batch]) -> usize {
    batches.iter().map(RecordBatch::num_rows).sum()
}

/// The batches as one.
pub fn concat(batches: &[Batch]) -> RecordBatch {
    let schema =
        batches.first().map(RecordBatch::schema).unwrap_or_else(|| Rc::new(Schema::empty()));
    concat_batches(&schema, batches).expect("batches of one schema")
}

/// The column `index` of `batches` as Int64 values.
pub fn ints(batches: &[Batch], index: usize) -> Vec<Option<i64>> {
    batches
        .iter()
        .flat_map(|batch| {
            let column = batch
                .column(index)
                .as_any()
                .downcast_ref::<Int64Array>()
                .expect("an Int64 column")
                .clone();
            column.iter().collect::<Vec<_>>()
        })
        .collect()
}

/// Runs a tree to its end with `units` units per step.
pub fn run_with(
    env: &StatementEnv,
    root: &mut Node,
    units: Option<u64>,
) -> (Vec<Batch>, StepStats) {
    let mut driver = match units {
        Some(units) => Driver::with_units(env, units),
        None => Driver::new(env, Budget::unlimited),
    };
    let out = driver.run(root).expect("the run ends");
    (out, driver.stats)
}

/// The tree `make` builds gives the same batches with no limit and with budgets of 1, 7 and 97 units, and no bounded
/// step spends more than its budget on more than one row.
pub fn assert_contract(name: &str, make: impl Fn() -> Node) {
    assert_contract_in(name, &env(), make);
}

/// [`assert_contract`] in the environment `env`.
pub fn assert_contract_in(name: &str, env: &StatementEnv, make: impl Fn() -> Node) {
    let (expected, _) = run_with(env, &mut make(), None);
    for units in [1u64, 7, 97] {
        let (out, stats) = run_with(env, &mut make(), Some(units));
        assert_eq!(
            out, expected,
            "{name}: the batches with {units} units differ from those with no limit"
        );
        assert_eq!(stats.over_budget, 0, "{name}: steps over a budget of {units} units: {stats:?}");
    }
}
