//! The memory of a statement and its spill (025 FR-034, FR-035): the buffers of its operators count in its account,
//! an operator past its limit spills, one that cannot spill fails with 146, the statement fails with 146 past the
//! node's limit per operation, a value over 16 MiB fails with 10334, a full disk ends with 14031, and no chunk of a
//! spill is larger than 1 MiB.

mod common;

use std::rc::Rc;

use common::aggregates::{Kind, aggregate};
use common::*;
use teseladb_columns::account::MemoryAccount;
use teseladb_columns::array::{ArrayRef, Int64Array, StringArray};
use teseladb_columns::record_batch::RecordBatch;
use teseladb_columns::schema::SortOptions;
use teseladb_sqlexec::aggregate::{AggregateMode, HashAggregate};
use teseladb_sqlexec::driver::{Driver, Node};
use teseladb_sqlexec::error::{
    BSON_OBJECT_TOO_LARGE, EXCEEDED_MEMORY_LIMIT, OUT_OF_DISK_SPACE, code_of,
};
use teseladb_sqlexec::operator::StatementEnv;
use teseladb_sqlexec::physical_expr::expressions::col;
use teseladb_sqlexec::project::Projection;
use teseladb_sqlexec::sort::ExternalSort;
use teseladb_sqlexec::source::BatchSource;
use teseladb_sqlexec::topk::TopK;
use teseladb_sqlplan::physical_common::sort_expr::PhysicalSortExpr;

fn by_n() -> Vec<PhysicalSortExpr> {
    let schema = numbers_schema();
    vec![PhysicalSortExpr {
        expr: col("n", &schema).expect("n"),
        options: SortOptions { descending: true, nulls_first: false },
    }]
}

fn source(count: i64) -> Node {
    Node::leaf(Box::new(BatchSource::new(numbers_schema(), numbers(count, 1024))))
}

fn aggregation(count: i64) -> Node {
    let schema = numbers_schema();
    let op = HashAggregate::try_new(
        AggregateMode::Single,
        vec![(col("n", &schema).expect("n"), "n".to_owned())],
        vec![aggregate(Kind::Sum, "n", &schema, "total")],
        schema,
    )
    .expect("an aggregation");
    Node::new(Box::new(op), vec![source(count)])
}

#[test]
fn the_buffers_of_the_operators_count_in_the_account_of_their_statement() {
    let account = MemoryAccount::new(1 << 32);
    let env = StatementEnv::new(0, 3, account.clone());
    let out = Driver::with_units(&env, 4096).run(&mut aggregation(100_000)).expect("the run ends");
    assert!(account.peak() > 1_000_000, "the groups were counted: {}", account.peak());
    let left = account.used();
    drop(out);
    assert!(account.used() < left, "the batches given go back to the account when freed");
}

#[test]
fn a_sort_past_its_limit_spills_in_chunks_of_at_most_a_mebibyte() {
    let env = env().with_operator_memory_limit(1 << 20);
    let long = "z".repeat(3 << 20);
    let batches: Vec<RecordBatch> = (0..6)
        .map(|i| {
            let n: ArrayRef = Rc::new(Int64Array::from(vec![i, i + 10]));
            let k: ArrayRef = Rc::new(Int64Array::from(vec![0, 0]));
            let s: ArrayRef = Rc::new(StringArray::from(vec![long.as_str(), "short"]));
            RecordBatch::try_new(numbers_schema(), vec![n, k, s]).expect("a batch")
        })
        .collect();
    let sort = ExternalSort::try_new(by_n(), numbers_schema()).expect("a sort");
    let leaf = Node::leaf(Box::new(BatchSource::new(numbers_schema(), batches)));
    let mut driver = Driver::with_units(&env, 997);
    let out = driver.run(&mut Node::new(Box::new(sort), vec![leaf])).expect("the run ends");
    assert!(driver.store.written_bytes > 6 * (3 << 20), "{}", driver.store.written_bytes);
    assert!(driver.store.largest_chunk <= 1 << 20, "{}", driver.store.largest_chunk);
    let mut expected: Vec<i64> = (0..6).flat_map(|i| [i, i + 10]).collect();
    expected.sort_by(|a, b| b.cmp(a));
    assert_eq!(ints(&out, 0), expected.into_iter().map(Some).collect::<Vec<_>>());
}

#[test]
fn an_operator_that_cannot_spill_fails_with_exceeded_memory_limit() {
    let env = env().with_operator_memory_limit(64 << 10);
    let topk = TopK::try_new(by_n(), numbers_schema(), 100_000).expect("a top-k");
    let error = Driver::with_units(&env, 4096)
        .run(&mut Node::new(Box::new(topk), vec![source(200_000)]))
        .expect_err("a top-k of 100,000 rows does not fit in 64 KiB");
    assert_eq!(code_of(&error), Some(EXCEEDED_MEMORY_LIMIT), "{error}");
}

#[test]
fn a_statement_past_the_node_limit_per_operation_fails_with_exceeded_memory_limit() {
    let env = StatementEnv::new(0, 3, MemoryAccount::new(1 << 20));
    let error = Driver::with_units(&env, 4096)
        .run(&mut aggregation(300_000))
        .expect_err("the statement holds more than 1 MiB");
    assert_eq!(code_of(&error), Some(EXCEEDED_MEMORY_LIMIT), "{error}");
}

#[test]
fn a_value_over_16_mib_fails_with_bson_object_too_large() {
    let schema = numbers_schema();
    let long = "x".repeat((16 << 20) + 1);
    let n: ArrayRef = Rc::new(Int64Array::from(vec![1]));
    let k: ArrayRef = Rc::new(Int64Array::from(vec![1]));
    let s: ArrayRef = Rc::new(StringArray::from(vec![long.as_str()]));
    let batch = RecordBatch::try_new(schema.clone(), vec![n, k, s]).expect("a batch");
    let projection =
        Projection::try_new(vec![(col("s", &schema).expect("s"), "s".to_owned())], &schema)
            .expect("a projection");
    let leaf = Node::leaf(Box::new(BatchSource::new(schema, vec![batch])));
    let error = Driver::with_units(&env(), 97)
        .run(&mut Node::new(Box::new(projection), vec![leaf]))
        .expect_err("too large");
    assert_eq!(code_of(&error), Some(BSON_OBJECT_TOO_LARGE), "{error}");
}

#[test]
fn a_spill_on_a_full_disk_ends_with_out_of_disk_space() {
    let env = env().with_operator_memory_limit(256 << 10);
    let sort = ExternalSort::try_new(by_n(), numbers_schema()).expect("a sort");
    let mut driver = Driver::with_units(&env, 997);
    driver.store.disk_bytes = Some(100_000);
    let error = driver
        .run(&mut Node::new(Box::new(sort), vec![source(100_000)]))
        .expect_err("the disk is full");
    assert_eq!(code_of(&error), Some(OUT_OF_DISK_SPACE), "{error}");
}
