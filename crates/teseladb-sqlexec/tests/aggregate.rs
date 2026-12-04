//! The aggregation by hash (025 FR-032): its partial and final halves, millions of groups, a table built in stretches
//! under a bounded budget, and the spill of its partitions to the temporary store with their merge afterwards.

mod common;

use std::collections::BTreeMap;
use std::rc::Rc;

use common::aggregates::{Kind, aggregate};
use common::*;
use teseladb_columns::array::{Array, Int64Array, RecordBatch};
use teseladb_columns::datatypes::SchemaRef;
use teseladb_sqlexec::aggregate::{AggregateMode, HashAggregate};
use teseladb_sqlexec::driver::{Driver, Node};
use teseladb_sqlexec::physical_expr::PhysicalExpr;
use teseladb_sqlexec::physical_expr::expressions::col;
use teseladb_sqlexec::source::BatchSource;

type Groups = BTreeMap<i64, (Option<i64>, Option<i64>)>;

fn by_key(schema: &SchemaRef, key: &str) -> Vec<(Rc<dyn PhysicalExpr>, String)> {
    vec![(col(key, schema).expect("the key"), key.to_owned())]
}

/// `SELECT key, test_sum(n), test_count(n) ... GROUP BY key` in `mode` over `input`.
fn grouped(mode: AggregateMode, key: &str, input: Node) -> Node {
    let schema = input.op().schema();
    let source_schema = numbers_schema();
    let aggregates = vec![
        aggregate(Kind::Sum, "n", &source_schema, "total"),
        aggregate(Kind::Count, "n", &source_schema, "rows"),
    ];
    // The final half reads the key by its name in the output of the partial half.
    let group_by = by_key(&schema, key);
    let op = HashAggregate::try_new(mode, group_by, aggregates, schema).expect("an aggregation");
    Node::new(Box::new(op), vec![input])
}

fn source(count: i64) -> Node {
    Node::leaf(Box::new(BatchSource::new(numbers_schema(), numbers(count, 1024))))
}

fn groups_of(batches: &[teseladb_sqlexec::operator::Batch]) -> Groups {
    let keys = ints(batches, 0);
    let sums = ints(batches, 1);
    let counts = ints(batches, 2);
    let mut groups = Groups::new();
    for ((key, sum), count) in keys.into_iter().zip(sums).zip(counts) {
        let previous = groups.insert(key.expect("a key"), (sum, count));
        assert!(previous.is_none(), "a group appears twice");
    }
    groups
}

fn oracle(count: i64, key: impl Fn(i64) -> i64) -> Groups {
    let mut groups = Groups::new();
    for n in 0..count {
        let entry = groups.entry(key(n)).or_insert((Some(0), Some(0)));
        entry.0 = entry.0.map(|sum| sum + n);
        entry.1 = entry.1.map(|rows| rows + 1);
    }
    groups
}

#[test]
fn the_single_aggregation_gives_each_group_its_sum_and_count() {
    let (out, _) =
        run_with(&env(), &mut grouped(AggregateMode::Single, "k", source(100_000)), Some(97));
    assert_eq!(groups_of(&out), oracle(100_000, |n| n % 7));
}

#[test]
fn the_final_half_over_the_partial_half_gives_what_the_single_gives() {
    let partial = grouped(AggregateMode::Partial, "k", source(50_000));
    let (out, _) = run_with(&env(), &mut grouped(AggregateMode::Final, "k", partial), None);
    assert_eq!(groups_of(&out), oracle(50_000, |n| n % 7));
}

/// `SELECT k, s, test_sum(n), test_count(n) ... GROUP BY k, s` in `mode` over `input`.
fn grouped_by_number_and_text(mode: AggregateMode, input: Node) -> Node {
    let schema = input.op().schema();
    let source_schema = numbers_schema();
    let aggregates = vec![
        aggregate(Kind::Sum, "n", &source_schema, "total"),
        aggregate(Kind::Count, "n", &source_schema, "rows"),
    ];
    let group_by = vec![
        (col("k", &schema).expect("the number"), "k".to_owned()),
        (col("s", &schema).expect("the text"), "s".to_owned()),
    ];
    let op = HashAggregate::try_new(mode, group_by, aggregates, schema).expect("an aggregation");
    Node::new(Box::new(op), vec![input])
}

/// A key of several columns with a text among them has its texts told by codes while they are few. With more
/// texts than their codes are for, the aggregation empties its groups, as when its memory is short, and goes on
/// with the keys written as they are: every group comes out once, with the rows it had before and after.
#[test]
fn an_aggregation_by_a_number_and_a_text_of_many_values_gives_each_group_once() {
    use teseladb_columns::array::AsArray;

    const ROWS: i64 = 100_000;
    // Every number twice, in rows far apart: its text comes while the texts are told by codes and after.
    let twice = || {
        let mut batches = numbers(ROWS, 1024);
        batches.extend(numbers(ROWS, 1024));
        Node::leaf(Box::new(BatchSource::new(numbers_schema(), batches)))
    };
    let check = |out: &[teseladb_sqlexec::operator::Batch]| {
        assert_eq!(rows(out), ROWS as usize, "a group for each number");
        let mut seen = vec![false; ROWS as usize];
        for batch in out {
            let numbers = batch.column(0).as_primitive::<teseladb_columns::datatypes::Int64Type>();
            let texts = batch.column(1).as_string::<i32>();
            let sums = batch.column(2).as_primitive::<teseladb_columns::datatypes::Int64Type>();
            let counts = batch.column(3).as_primitive::<teseladb_columns::datatypes::Int64Type>();
            for row in 0..batch.num_rows() {
                let n: i64 = texts.value(row).parse().expect("the text of a number");
                assert!(!std::mem::replace(&mut seen[n as usize], true), "the group of {n} twice");
                assert_eq!(numbers.value(row), n % 7);
                assert_eq!((sums.value(row), counts.value(row)), (2 * n, 2), "the group of {n}");
            }
        }
    };
    let env = env();
    let mut driver = Driver::with_units(&env, 4096);
    let out = driver
        .run(&mut grouped_by_number_and_text(AggregateMode::Single, twice()))
        .expect("the run ends");
    check(&out);
    assert!(driver.store.written_bytes > 0, "the groups told by codes were not emptied");
    assert_eq!(driver.store.open_files(), 0, "the spill files are removed");
    let partial = grouped_by_number_and_text(AggregateMode::Partial, twice());
    let (out, _) =
        run_with(&env, &mut grouped_by_number_and_text(AggregateMode::Final, partial), Some(997));
    check(&out);
}

/// The final and the single halves keep their groups together while they fit, as the partial half does, and
/// split them among the partitions they spill one by one only when their memory is short. Split from the start,
/// each batch was taken apart by the hash of its keys and the values of every aggregate copied for each
/// partition: the aggregation by eight segments after a join of ten million rows took 12.5 ns a row (025
/// campaign, profiled pass `j4-all`). Groups kept together come out in the order they came.
#[test]
fn an_aggregation_that_fits_keeps_its_groups_together_and_gives_them_in_the_order_they_came() {
    let in_order: Vec<Option<i64>> = (0..10_000).map(Some).collect();
    let (out, _) =
        run_with(&env(), &mut grouped(AggregateMode::Single, "n", source(10_000)), Some(997));
    assert_eq!(ints(&out, 0), in_order);
    let partial = grouped(AggregateMode::Partial, "n", source(10_000));
    let (out, _) = run_with(&env(), &mut grouped(AggregateMode::Final, "n", partial), None);
    assert_eq!(ints(&out, 0), in_order);
}

#[test]
fn the_aggregation_gives_the_same_batches_under_any_budget() {
    assert_contract("aggregation", || grouped(AggregateMode::Single, "n", source(20_000)));
    assert_contract("partial aggregation", || grouped(AggregateMode::Partial, "k", source(20_000)));
}

#[test]
fn a_million_groups_are_built_in_stretches_and_all_come_out() {
    let env = env();
    let mut driver = Driver::with_units(&env, 4096);
    let out = driver
        .run(&mut grouped(AggregateMode::Single, "n", source(1_000_000)))
        .expect("the run ends");
    assert_eq!(rows(&out), 1_000_000);
    assert_eq!(driver.stats.over_budget, 0, "{:?}", driver.stats);
    let groups = groups_of(&out);
    assert_eq!(groups.get(&999_999), Some(&(Some(999_999), Some(1))));
}

#[test]
fn a_final_aggregation_over_its_limit_spills_its_partitions_and_merges_them_back() {
    // 200,000 groups hold some 12 MB: over a limit of 4 MiB, under 16 partitions of it.
    let env = env().with_operator_memory_limit(4 << 20);
    let mut driver = Driver::with_units(&env, 997);
    let partial = grouped(AggregateMode::Partial, "n", source(200_000));
    let out = driver.run(&mut grouped(AggregateMode::Final, "n", partial)).expect("the run ends");
    assert!(driver.store.written_bytes > 0, "nothing was spilled");
    assert!(driver.store.largest_chunk <= 1 << 20);
    assert_eq!(driver.store.open_files(), 0, "the spill files are removed");
    assert_eq!(groups_of(&out), oracle(200_000, |n| n));
}

/// A partial half whose groups are nearly as many as its rows groups them for nothing: the final half groups them
/// again. With a million groups in ten million rows it gave nine million states, and the two halves spent a third of
/// the node's CPU in the table of groups (025 campaign, profiled pass t2-all). Once it has read its first rows and
/// four of every five were a new group, it gives the rest as states without grouping them.
#[test]
fn a_partial_aggregation_that_does_not_reduce_its_rows_gives_the_rest_as_states() {
    const ROWS: i64 = 200_000;
    const KEYS: i64 = 100_000;
    // Each key twice, a hundred thousand rows apart: grouped whole, the partial half would give one state a key.
    let two_each = || {
        let batches = numbers(ROWS, 1024)
            .into_iter()
            .map(|batch| {
                let keys =
                    batch.column(0).as_any().downcast_ref::<Int64Array>().expect("the numbers");
                let folded: Int64Array = keys.iter().map(|n| n.map(|n| n % KEYS)).collect();
                let mut columns = batch.columns().to_vec();
                columns[0] = Rc::new(folded);
                RecordBatch::try_new(batch.schema(), columns).expect("a batch")
            })
            .collect();
        Node::leaf(Box::new(BatchSource::new(numbers_schema(), batches)))
    };
    let mut partial = grouped(AggregateMode::Partial, "n", two_each());
    let schema = partial.op().schema();
    let (states, _) = run_with(&env(), &mut partial, Some(500));
    assert!(
        rows(&states) > KEYS as usize + (ROWS - KEYS) as usize / 2,
        "{} states: the rows after the first ones were grouped again",
        rows(&states)
    );
    let states = Node::leaf(Box::new(BatchSource::new(schema, states)));
    let (out, _) = run_with(&env(), &mut grouped(AggregateMode::Final, "n", states), Some(500));
    let groups = groups_of(&out);
    assert_eq!(groups.len(), KEYS as usize);
    assert!(groups.values().all(|(_, count)| *count == Some(2)), "each key counted twice");
    // A few groups in many rows are reduced, and stay grouped: seven states.
    let (few, _) =
        run_with(&env(), &mut grouped(AggregateMode::Partial, "k", source(ROWS)), Some(500));
    assert_eq!(rows(&few), 7);
    // What it gives does not depend on where the budget cuts its steps.
    assert_contract("a partial aggregation that passes its rows on", || {
        grouped(AggregateMode::Partial, "n", two_each())
    });
}

/// Only the final half writes its groups to the temporary store a partition at a time: the partial half gives all
/// its states early when it is over its limit. It split its rows among sixteen partitions all the same, each batch
/// taken apart by the hash of its keys and the values of every aggregate copied for each partition: 58 ms of the
/// 685 ms of an aggregation of 200 groups over ten million rows (025 campaign, profiled pass t2-all: `take` 4.4 %
/// and the split 4.2 % of the node's CPU). With one partition its states come in the order their groups were first
/// seen.
#[test]
fn a_partial_aggregation_keeps_its_groups_together_and_gives_them_in_the_order_they_came() {
    let (states, _) =
        run_with(&env(), &mut grouped(AggregateMode::Partial, "k", source(20_000)), Some(97));
    assert_eq!(ints(&states, 0), (0..7).map(Some).collect::<Vec<_>>());
    // The final half over them gives what one aggregation gives.
    let partial = grouped(AggregateMode::Partial, "k", source(20_000));
    let (out, _) = run_with(&env(), &mut grouped(AggregateMode::Final, "k", partial), Some(97));
    assert_eq!(groups_of(&out), oracle(20_000, |n| n % 7));
}

#[test]
fn a_partial_aggregation_over_its_limit_emits_early_and_the_final_half_still_merges() {
    let mut partial = grouped(AggregateMode::Partial, "n", source(100_000));
    let schema = partial.op().schema();
    let (states, _) =
        run_with(&env().with_operator_memory_limit(256 << 10), &mut partial, Some(500));
    assert!(rows(&states) > 100_000 / 16, "the partial half gave its states more than once");
    let states = Node::leaf(Box::new(BatchSource::new(schema, states)));
    let (out, _) = run_with(&env(), &mut grouped(AggregateMode::Final, "n", states), Some(500));
    assert_eq!(groups_of(&out), oracle(100_000, |n| n));
}

#[test]
fn a_partial_aggregation_of_a_few_groups_past_its_limit_gives_the_states_of_its_groups_at_every_batch()
 {
    // Seven groups among sixteen partitions, over a limit of one byte: every batch gives the states of the groups it
    // holds, and the partitions without groups give nothing.
    let mut partial = grouped(AggregateMode::Partial, "k", source(20_000));
    let schema = partial.op().schema();
    let (states, _) = run_with(&env().with_operator_memory_limit(1), &mut partial, Some(97));
    let batches = 20_000_usize.div_ceil(1024);
    assert_eq!(rows(&states), 7 * batches, "seven states per batch read");
    let states = Node::leaf(Box::new(BatchSource::new(schema, states)));
    let (out, _) = run_with(&env(), &mut grouped(AggregateMode::Final, "k", states), Some(97));
    assert_eq!(groups_of(&out), oracle(20_000, |n| n % 7));
}

#[test]
fn a_spilled_file_whose_rows_end_on_a_weighing_mark_is_merged_whole() {
    // Batches of one row: every row merged back is a mark where the merge is weighed, the last one too, so the end of
    // the file adds no weighing of its own.
    let env = env().with_operator_memory_limit(16 << 10).with_batch_rows(1);
    let (out, stats) =
        run_with(&env, &mut grouped(AggregateMode::Single, "n", source(4_000)), Some(97));
    assert!(stats.io_requests > 0, "the groups are spilled");
    assert_eq!(groups_of(&out), oracle(4_000, |n| n));
}

#[test]
fn a_spilled_partition_that_does_not_fit_when_merged_is_split_again_with_a_new_seed() {
    // A sixteenth of 200,000 groups is over 256 KiB: each spilled partition is split again on its way back.
    let env = env().with_operator_memory_limit(256 << 10);
    let mut driver = Driver::with_units(&env, 997);
    let out = driver
        .run(&mut grouped(AggregateMode::Single, "n", source(200_000)))
        .expect("the partitions are split until they fit");
    assert_eq!(driver.stats.over_budget, 0, "{:?}", driver.stats);
    assert!(driver.store.largest_chunk <= 1 << 20);
    assert_eq!(driver.store.open_files(), 0, "the spill files are removed");
    assert_eq!(groups_of(&out), oracle(200_000, |n| n));
}

#[test]
fn a_spilling_aggregation_gives_the_same_batches_in_the_same_order_under_any_budget() {
    // What spills is decided by an estimate made of the groups, not of what the accumulators' vectors reserved for
    // the slices the budget cut, and the merge back is weighed at the same rows: the same groups come out in the
    // same order whatever the budget.
    let env = env().with_operator_memory_limit(64 << 10);
    assert_contract_in("final over partial, spilled and split again", &env, || {
        grouped(AggregateMode::Final, "n", grouped(AggregateMode::Partial, "n", source(30_000)))
    });
    assert_contract_in("single, spilled and split again", &env, || {
        grouped(AggregateMode::Single, "n", source(30_000))
    });
    assert_contract_in("partial, given early", &env, || {
        grouped(AggregateMode::Partial, "n", source(30_000))
    });
}

#[test]
fn a_final_aggregation_split_again_gives_the_same_groups_under_any_budget() {
    // Every group once with its sum and count, whatever the budget (their order is checked by
    // `a_spilling_aggregation_gives_the_same_batches_in_the_same_order_under_any_budget`).
    let env = env().with_operator_memory_limit(64 << 10);
    let make =
        || grouped(AggregateMode::Final, "n", grouped(AggregateMode::Partial, "n", source(30_000)));
    for units in [None, Some(1), Some(7), Some(97)] {
        let (out, stats) = run_with(&env, &mut make(), units);
        assert_eq!(groups_of(&out), oracle(30_000, |n| n), "{units:?}");
        assert_eq!(stats.over_budget, 0, "{units:?}: {stats:?}");
    }
}

#[test]
fn groups_that_do_not_fit_however_they_are_split_are_bounded_by_the_statement_limit_only() {
    // One group is already over an operator limit of a few bytes: no split makes it fit, so a partition holding one
    // group may pass that limit and only the statement's limit ends it (research.md, execution: indivisible group).
    let env = env().with_operator_memory_limit(16);
    let out = Driver::with_units(&env, 997)
        .run(&mut grouped(AggregateMode::Single, "n", source(5_000)))
        .expect("bounded by the statement only");
    assert_eq!(groups_of(&out), oracle(5_000, |n| n));
    let tight = teseladb_sqlexec::operator::StatementEnv::new(
        1_700_000_000_000_000,
        42,
        teseladb_columns::account::MemoryAccount::new(1 << 10),
    )
    .with_operator_memory_limit(16);
    let error = Driver::with_units(&tight, 997)
        .run(&mut grouped(AggregateMode::Single, "n", source(5_000)))
        .expect_err("past the statement's limit");
    assert_eq!(teseladb_sqlexec::error::code_of(&error), Some(146), "{error}");
}

#[test]
fn a_partition_is_given_by_stretches_moving_each_group_state_once() {
    // One partition of 20,000 groups given 7 groups a step: giving the first groups of the accumulators each time
    // would move the groups left behind again and again, some 20,000² / 14 moves.
    let source_schema = numbers_schema();
    let op = HashAggregate::try_new(
        AggregateMode::Single,
        by_key(&source_schema, "n"),
        vec![
            aggregate(Kind::Sum, "n", &source_schema, "total"),
            aggregate(Kind::Count, "n", &source_schema, "rows"),
        ],
        source_schema,
    )
    .expect("an aggregation")
    .with_fanout(1);
    let mut root = Node::new(Box::new(op), vec![source(20_000)]);
    common::aggregates::take_moved();
    let (out, stats) = run_with(&env(), &mut root, Some(7));
    let moved = common::aggregates::take_moved();
    assert_eq!(groups_of(&out), oracle(20_000, |n| n));
    assert_eq!(stats.over_budget, 0, "{stats:?}");
    assert!(moved <= 2 * 20_000, "the emission moved {moved} group states for 2 × 20,000 groups");
}

#[test]
fn an_aggregation_without_groups_keeps_one_partition_ignores_filters_of_another_count_and_skips_empty_batches()
 {
    let schema = numbers_schema();
    let aggregates = vec![
        aggregate(Kind::Sum, "n", &schema, "total"),
        aggregate(Kind::Count, "n", &schema, "rows"),
    ];
    let filter: Rc<dyn PhysicalExpr> = teseladb_sqlexec::physical_expr::expressions::lit(false);
    let op = HashAggregate::try_new(AggregateMode::Single, Vec::new(), aggregates, schema)
        .expect("an aggregation")
        .with_fanout(4)
        // One filter for two aggregates: not theirs, so neither is filtered.
        .with_filters(vec![Some(filter)]);
    use teseladb_sqlexec::operator::Operator;
    assert_eq!((op.name(), op.inputs(), op.schema().fields().len()), ("HashAggregate", 1, 2));
    let mut batches = numbers(10, 1024);
    let empty = batches[0].slice(0, 0);
    batches.insert(0, empty);
    let input = Node::leaf(Box::new(BatchSource::new(numbers_schema(), batches)));
    let mut root = Node::new(Box::new(op), vec![input]);
    let (out, _) = run_with(&env(), &mut root, Some(3));
    assert_eq!((ints(&out, 0), ints(&out, 1)), (vec![Some(45)], vec![Some(10)]));
    assert!(format!("{:?}", root.op()).contains("Partition"), "{:?}", root.op());
}

#[test]
fn a_final_half_without_groups_over_no_states_gives_one_row() {
    let schema = numbers_schema();
    let aggregates = || {
        vec![
            aggregate(Kind::Sum, "n", &schema, "total"),
            aggregate(Kind::Count, "n", &schema, "rows"),
        ]
    };
    let partial =
        HashAggregate::try_new(AggregateMode::Partial, Vec::new(), aggregates(), numbers_schema())
            .expect("a partial half");
    use teseladb_sqlexec::operator::Operator;
    let states = partial.schema();
    assert_eq!(partial.name(), "PartialAggregate");
    let op =
        HashAggregate::try_new(AggregateMode::Final, Vec::new(), aggregates(), Rc::clone(&states))
            .expect("a final half");
    assert_eq!(op.name(), "FinalAggregate");
    let empty = Node::leaf(Box::new(BatchSource::new(states, Vec::new())));
    let (out, _) = run_with(&env(), &mut Node::new(Box::new(op), vec![empty]), None);
    assert_eq!(rows(&out), 1);
    assert_eq!(ints(&out, 1), vec![Some(0)]);
}

#[test]
fn an_aggregation_without_groups_over_no_rows_gives_one_row() {
    let schema = numbers_schema();
    let aggregates = vec![
        aggregate(Kind::Sum, "n", &schema, "total"),
        aggregate(Kind::Count, "n", &schema, "rows"),
    ];
    let op = HashAggregate::try_new(AggregateMode::Single, Vec::new(), aggregates, schema)
        .expect("an aggregation");
    let empty = Node::leaf(Box::new(BatchSource::new(numbers_schema(), Vec::new())));
    let (out, _) = run_with(&env(), &mut Node::new(Box::new(op), vec![empty]), None);
    assert_eq!(rows(&out), 1);
    assert_eq!(ints(&out, 0), vec![None]);
    assert_eq!(ints(&out, 1), vec![Some(0)]);
}
