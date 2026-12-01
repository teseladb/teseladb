//! The nested loop join (025 FR-050): a join without equality and a cross join, by batches, with a bounded step.

mod common;

use std::rc::Rc;

use common::*;
use teseladb_columns::array::{Array, ArrayRef, Int64Array};
use teseladb_columns::datatypes::{DataType, Field, Schema, SchemaRef};
use teseladb_columns::record_batch::{RecordBatch, RecordBatchOptions};
use teseladb_sqlexec::driver::Node;
use teseladb_sqlexec::join::{JoinType, NestedLoopJoin};
use teseladb_sqlexec::physical_expr::PhysicalExpr;
use teseladb_sqlexec::physical_expr::expressions::{binary, col};
use teseladb_sqlexec::source::BatchSource;
use teseladb_sqlplan::expr::Operator as Op;

fn side(name: &str, values: Vec<i64>, per_batch: usize) -> (SchemaRef, Node) {
    let schema = Rc::new(Schema::new(vec![Field::new(name, DataType::Int64, false)]));
    let batches = values
        .chunks(per_batch)
        .map(|chunk| {
            let column: ArrayRef = Rc::new(Int64Array::from(chunk.to_vec()));
            RecordBatch::try_new(schema.clone(), vec![column]).expect("a batch")
        })
        .collect();
    (schema.clone(), Node::leaf(Box::new(BatchSource::new(schema, batches))))
}

/// `a < b` over the joined schema.
fn less(schema: &Schema) -> Rc<dyn PhysicalExpr> {
    binary(col("a", schema).expect("a"), Op::Lt, col("b", schema).expect("b"), schema)
        .expect("a < b")
}

fn join(kind: JoinType, left: Vec<i64>, right: Vec<i64>, with_filter: bool) -> Node {
    let (left_schema, left) = side("a", left, 37);
    let (right_schema, right) = side("b", right, 11);
    let joined = Schema::new(vec![
        Field::new("a", DataType::Int64, true),
        Field::new("b", DataType::Int64, true),
    ]);
    let filter = with_filter.then(|| less(&joined));
    let op = NestedLoopJoin::try_new(kind, left_schema, right_schema, filter).expect("a join");
    Node::new(Box::new(op), vec![left, right])
}

fn pairs(out: &[RecordBatch]) -> Vec<(Option<i64>, Option<i64>)> {
    let mut pairs: Vec<_> = ints(out, 0).into_iter().zip(ints(out, 1)).collect();
    pairs.sort();
    pairs
}

#[test]
fn a_join_without_equality_gives_the_pairs_its_condition_keeps() {
    let (out, _) = run_with(
        &env(),
        &mut join(JoinType::Inner, (0..100).collect(), (0..50).collect(), true),
        Some(97),
    );
    let mut expected = Vec::new();
    for a in 0..100 {
        for b in 0..50 {
            if a < b {
                expected.push((Some(a), Some(b)));
            }
        }
    }
    assert_eq!(pairs(&out), expected);
}

#[test]
fn a_left_join_without_equality_keeps_the_left_rows_without_a_pair() {
    let (out, _) =
        run_with(&env(), &mut join(JoinType::Left, vec![1, 5, 9], vec![2, 6], true), None);
    assert_eq!(
        pairs(&out),
        vec![(Some(1), Some(2)), (Some(1), Some(6)), (Some(5), Some(6)), (Some(9), None)]
    );
}

#[test]
fn a_semi_join_without_equality_gives_each_left_row_with_a_pair_once_and_an_anti_join_the_others() {
    let left: Vec<i64> = (0..100).collect();
    let right: Vec<i64> = vec![10, 40, 60];
    for (kind, expected) in [
        (JoinType::Semi, (0..60).collect::<Vec<i64>>()),
        (JoinType::Anti, (60..100).collect::<Vec<i64>>()),
    ] {
        let (out, stats) =
            run_with(&env(), &mut join(kind, left.clone(), right.clone(), true), Some(7));
        assert_eq!(out.first().map(|batch| batch.num_columns()), Some(1), "{kind:?}: left only");
        let mut got: Vec<i64> = ints(&out, 0).into_iter().flatten().collect();
        got.sort_unstable();
        assert_eq!(got, expected, "{kind:?}");
        assert_eq!(stats.over_budget, 0, "{kind:?}: {stats:?}");
        assert_contract("semi or anti nested loop", || {
            join(kind, (0..120).collect(), (0..40).collect(), true)
        });
    }
}

#[test]
fn a_cross_join_gives_every_pair_with_a_bounded_step() {
    let env = env();
    let (out, stats) = run_with(
        &env,
        &mut join(JoinType::Cross, (0..200).collect(), (0..30).collect(), false),
        Some(97),
    );
    assert_eq!(out.iter().map(|batch| batch.num_rows()).sum::<usize>(), 6000);
    assert_eq!(stats.over_budget, 0, "{stats:?}");
    assert!(out.iter().all(|batch| batch.column(1).null_count() == 0));
}

#[test]
fn a_right_side_given_as_slices_of_one_batch_weighs_that_batch_once() {
    // A right side of 1,000 rows (8,000 bytes) given in ten slices of one batch, as an operator gives a batch in
    // steps, kept within 16 KiB: weighed slice by slice it would be counted ten times.
    let (left_schema, left) = side("a", vec![1, 2, 3], 37);
    let right_schema = Rc::new(Schema::new(vec![Field::new("b", DataType::Int64, false)]));
    let column: ArrayRef = Rc::new(Int64Array::from_iter_values(0..1_000));
    let whole = RecordBatch::try_new(right_schema.clone(), vec![column]).expect("a batch");
    let slices = (0..1_000).step_by(100).map(|from| whole.slice(from, 100)).collect();
    let right = Node::leaf(Box::new(BatchSource::new(right_schema.clone(), slices)));
    let op =
        NestedLoopJoin::try_new(JoinType::Cross, left_schema, right_schema, None).expect("a join");
    let env = env().with_operator_memory_limit(16 << 10);
    let (out, _) = run_with(&env, &mut Node::new(Box::new(op), vec![left, right]), Some(97));
    assert_eq!(out.iter().map(|batch| batch.num_rows()).sum::<usize>(), 3_000);
}

#[test]
fn a_cross_join_with_a_right_side_without_columns_gives_a_left_row_per_right_row() {
    // A right side read only for its rows (none of its columns is read above the join) has batches without
    // columns, given by their row count: each left row comes once per right row.
    let right_schema: SchemaRef = Rc::new(Schema::empty());
    let rows = |count: usize| {
        RecordBatch::try_new_with_options(
            right_schema.clone(),
            Vec::new(),
            &RecordBatchOptions::new().with_row_count(Some(count)),
        )
        .expect("a batch without columns")
    };
    for kind in [JoinType::Cross, JoinType::Inner, JoinType::Left] {
        let (left_schema, left) = side("a", vec![1, 2, 3], 37);
        let right =
            Node::leaf(Box::new(BatchSource::new(right_schema.clone(), vec![rows(2), rows(1)])));
        let op =
            NestedLoopJoin::try_new(kind, left_schema, right_schema.clone(), None).expect("a join");
        let (out, _) = run_with(&env(), &mut Node::new(Box::new(op), vec![left, right]), None);
        let mut values = ints(&out, 0);
        values.sort();
        assert_eq!(values, [1_i64, 1, 1, 2, 2, 2, 3, 3, 3].map(Some), "{kind:?}");
    }
}

#[test]
fn the_nested_loop_gives_the_same_batches_under_any_budget() {
    assert_contract("nested loop", || {
        join(JoinType::Inner, (0..120).collect(), (0..40).collect(), true)
    });
    assert_contract("cross", || join(JoinType::Cross, (0..50).collect(), (0..20).collect(), false));
}
