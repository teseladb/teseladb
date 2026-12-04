//! The sort (025 FR-033): sorted runs on the temporary store, a merge that resumes where a step stopped, and a top-k
//! that keeps only the rows of its limit.

mod common;

use std::rc::Rc;

use common::*;
use teseladb_columns::array::{ArrayRef, Int64Array, StringArray};
use teseladb_columns::datatypes::Schema;
use teseladb_columns::record_batch::RecordBatch;
use teseladb_columns::schema::SortOptions;
use teseladb_sqlexec::budget::Budget;
use teseladb_sqlexec::driver::{Driver, Node};
use teseladb_sqlexec::operator::Inputs;
use teseladb_sqlexec::physical_expr::expressions::col;
use teseladb_sqlexec::sort::keys::{SortKeys, sort_batch};
use teseladb_sqlexec::sort::merge::{MergeStep, Merger, RunSource};
use teseladb_sqlexec::sort::{ExternalSort, SortedMerge};
use teseladb_sqlexec::source::BatchSource;
use teseladb_sqlexec::topk::TopK;
use teseladb_sqlplan::physical_common::sort_expr::PhysicalSortExpr;

/// The numbers 0..count in a scrambled order, with `k = n % 7` and `s` the text of `n`.
fn scrambled(count: i64, per_batch: i64) -> Vec<RecordBatch> {
    let order: Vec<i64> = (0..count).map(|i| (i * 7_919) % count).collect();
    order
        .chunks(per_batch as usize)
        .map(|chunk| {
            let n: ArrayRef = Rc::new(Int64Array::from(chunk.to_vec()));
            let k: ArrayRef = Rc::new(Int64Array::from_iter_values(chunk.iter().map(|v| v % 7)));
            let s: ArrayRef =
                Rc::new(StringArray::from_iter_values(chunk.iter().map(|v| v.to_string())));
            RecordBatch::try_new(numbers_schema(), vec![n, k, s]).expect("a batch")
        })
        .collect()
}

/// `k` ascending, then `n` descending.
fn by_k_then_n_desc(schema: &Schema) -> Vec<PhysicalSortExpr> {
    vec![
        PhysicalSortExpr { expr: col("k", schema).expect("k"), options: SortOptions::default() },
        PhysicalSortExpr {
            expr: col("n", schema).expect("n"),
            options: SortOptions { descending: true, nulls_first: false },
        },
    ]
}

fn expected(count: i64) -> Vec<Option<i64>> {
    let mut values: Vec<i64> = (0..count).collect();
    values.sort_by_key(|&n| (n % 7, std::cmp::Reverse(n)));
    values.into_iter().map(Some).collect()
}

/// The merge of `batches`, each sorted by `exprs` into a run in memory: its rows, and the whole keys it compared.
fn merged(batches: &[RecordBatch], exprs: Vec<PhysicalSortExpr>) -> (Vec<RecordBatch>, u64) {
    let schema = numbers_schema();
    let keys = SortKeys::try_new(exprs, &schema).expect("the keys");
    let runs = batches
        .iter()
        .map(|batch| RunSource::Memory([sort_batch(&keys, batch).expect("a run")].into()))
        .collect();
    let mut merger = Merger::new(keys, None, schema, runs, 1024, None);
    let mut inputs = Inputs::new(0);
    let mut out = Vec::new();
    loop {
        match merger.step(&mut Budget::new(97), &mut inputs).expect("a step") {
            MergeStep::Batch(batch) => out.push(batch),
            MergeStep::Yield => {}
            MergeStep::Done => return (out, merger.whole_key_compares()),
            other => panic!("a merge of runs in memory asked for {other:?}"),
        }
    }
}

/// The tree of a merge compares the next rows of two runs at every node from a leaf to the root, for each row it
/// gives. With every key read from the batch of its run, those comparisons were a third of the CPU of a window over
/// ten million rows, whose order is merged from hundreds of runs (025 campaign, profiled pass t2-all:
/// `Merger::is_after` 29.2 % of its own, 32.0 % with the comparison of the bytes). The first bytes of each run's next
/// key are kept beside the tree, and two keys are read whole only when those bytes are the same.
#[test]
fn a_merge_reads_two_whole_keys_only_when_their_first_bytes_are_the_same() {
    let by_n = |schema: &Schema| {
        vec![PhysicalSortExpr {
            expr: col("n", schema).expect("n"),
            options: SortOptions::default(),
        }]
    };
    let schema = numbers_schema();
    // A hundred runs of a hundred rows, every key another number: no two keys start the same.
    let batches = scrambled(10_000, 100);
    let (out, whole) = merged(&batches, by_n(&schema));
    assert_eq!(ints(&out, 0), (0..10_000).map(Some).collect::<Vec<_>>());
    assert_eq!(whole, 0, "whole keys compared for keys that differ in their first bytes");
    // By `k`, seven values, and then `n`: the keys of a `k` share their first bytes and differ after them. They are
    // read whole, and the order is still the order of the sort.
    let (out, whole) = merged(&batches, by_k_then_n_desc(&schema));
    assert_eq!(ints(&out, 0), expected(10_000));
    assert!(whole > 0, "keys with the same first bytes were told apart without reading them");
    // Texts shorter than the bytes kept, one the start of another: `s` is the text of `n`.
    let by_s = vec![PhysicalSortExpr {
        expr: col("s", &schema).expect("s"),
        options: SortOptions::default(),
    }];
    let (out, _) = merged(&batches, by_s);
    let mut texts: Vec<String> = (0..10_000).map(|n| n.to_string()).collect();
    texts.sort();
    let given: Vec<String> = out
        .iter()
        .flat_map(|batch| {
            let s = batch.column(2).as_any().downcast_ref::<StringArray>().expect("texts");
            (0..batch.num_rows()).map(|row| s.value(row).to_owned()).collect::<Vec<_>>()
        })
        .collect();
    assert_eq!(given, texts);
}

fn sort_node(batches: Vec<RecordBatch>, fetch: Option<usize>) -> Node {
    let schema = numbers_schema();
    let sort = ExternalSort::try_new(by_k_then_n_desc(&schema), schema.clone())
        .expect("a sort")
        .with_fetch(fetch);
    Node::new(Box::new(sort), vec![Node::leaf(Box::new(BatchSource::new(schema, batches)))])
}

#[test]
fn a_sort_in_memory_gives_the_order_of_its_keys() {
    let (out, _) = run_with(&env(), &mut sort_node(scrambled(20_000, 1000), None), Some(97));
    assert_eq!(ints(&out, 0), expected(20_000));
}

#[test]
fn a_sort_over_its_limit_writes_sorted_runs_and_merges_them() {
    let env = env().with_operator_memory_limit(512 << 10);
    let mut driver = Driver::with_units(&env, 997);
    let out = driver.run(&mut sort_node(scrambled(200_000, 1024), None)).expect("the run ends");
    assert!(driver.store.written_bytes > 0, "nothing was spilled");
    assert!(driver.store.largest_chunk <= 1 << 20);
    assert_eq!(driver.store.open_files(), 0, "the runs are removed once merged");
    assert_eq!(driver.stats.over_budget, 0, "{:?}", driver.stats);
    assert_eq!(ints(&out, 0), expected(200_000));
}

/// Every sorted batch is a run of its own until they are merged, and the last merge reads every run at once. A
/// sort that may hold more than a run's worth of sorted batches, but not a run merged from them beside them,
/// merges them into a run on the temporary store: merging the 1,221 batches of ten million rows at once took
/// 4.0 s, and 2.4 s in runs of 100 MiB. With room for the run it stays in memory (the unit test of the sort).
#[test]
fn a_sort_without_room_for_a_run_in_memory_merges_its_batches_into_runs_on_the_store() {
    let env = env().with_operator_memory_limit(400 << 10);
    let schema = numbers_schema();
    let sort = ExternalSort::try_new(by_k_then_n_desc(&schema), schema.clone())
        .expect("a sort")
        .with_run_bytes(256 << 10);
    let source = BatchSource::new(schema, scrambled(100_000, 1024));
    let mut root = Node::new(Box::new(sort), vec![Node::leaf(Box::new(source))]);
    let mut driver = Driver::with_units(&env, 4_096);
    let out = driver.run(&mut root).expect("the run ends");
    assert!(driver.store.written_bytes > 0, "its batches were merged all at once");
    assert_eq!(driver.store.open_files(), 0, "the runs are removed once merged");
    assert_eq!(ints(&out, 0), expected(100_000));
}

/// The merge keeps the first bytes of each run's next key as a number and, for a run with no next row, the
/// largest number: a key may start with those same bytes, sixteen of ones, as sixteen texts that are null and sort
/// last do. Its rows are rows all the same: they come out, in their order, before the merge ends.
#[test]
fn rows_whose_keys_start_as_a_run_that_ended_are_merged_in_their_order() {
    use teseladb_columns::array::new_null_array;
    use teseladb_columns::datatypes::{DataType, Field};

    const TEXTS: usize = 16;
    const ROWS: i64 = 60;
    let mut fields: Vec<Field> =
        (0..TEXTS).map(|at| Field::new(format!("t{at}"), DataType::Utf8, true)).collect();
    fields.push(Field::new("n", DataType::Int64, false));
    let schema = Rc::new(Schema::new(fields));
    let batches: Vec<RecordBatch> = (0..ROWS)
        .step_by(5)
        .map(|first| {
            let mut columns: Vec<ArrayRef> =
                (0..TEXTS).map(|_| new_null_array(&DataType::Utf8, 5)).collect();
            columns.push(Rc::new(Int64Array::from_iter_values(
                (first..first + 5).map(|n| (n * 7) % ROWS),
            )));
            RecordBatch::try_new(Rc::clone(&schema), columns).expect("a batch")
        })
        .collect();
    let last = SortOptions { descending: false, nulls_first: false };
    let mut by: Vec<PhysicalSortExpr> = (0..TEXTS)
        .map(|at| PhysicalSortExpr {
            expr: col(&format!("t{at}"), &schema).expect("a text"),
            options: last,
        })
        .collect();
    by.push(PhysicalSortExpr { expr: col("n", &schema).expect("n"), options: last });
    let sort = ExternalSort::try_new(by, Rc::clone(&schema)).expect("a sort");
    let source = BatchSource::new(Rc::clone(&schema), batches);
    let mut root = Node::new(Box::new(sort), vec![Node::leaf(Box::new(source))]);
    let env = env();
    let mut driver = Driver::with_units(&env, 64);

    let out = driver.run(&mut root).expect("the run ends");

    assert_eq!(ints(&out, TEXTS), (0..ROWS).map(Some).collect::<Vec<_>>());
}

#[test]
fn the_merge_resumes_where_a_step_stopped_and_gives_the_same_batches() {
    let env = env().with_operator_memory_limit(256 << 10);
    assert_contract_in("sort with spill", &env, || sort_node(scrambled(30_000, 1000), None));
    assert_contract("sort in memory", || sort_node(scrambled(5_000, 333), None));
}

#[test]
fn a_sort_with_a_fetch_gives_its_first_rows_and_removes_the_runs_it_did_not_read() {
    let env = env().with_operator_memory_limit(256 << 10);
    let mut driver = Driver::with_units(&env, 997);
    let out = driver.run(&mut sort_node(scrambled(50_000, 1000), Some(10))).expect("the run ends");
    assert_eq!(ints(&out, 0), expected(50_000)[..10].to_vec());
    assert_eq!(driver.store.open_files(), 0);
}

/// The numbers of [`scrambled`] in the order they arrive, sorted by `k` alone: those of the same `k` keep that order.
fn arrival_order_by_k(count: i64) -> Vec<Option<i64>> {
    let mut values: Vec<i64> = (0..count).map(|i| (i * 7_919) % count).collect();
    values.sort_by_key(|&n| n % 7);
    values.into_iter().map(Some).collect()
}

fn sort_by_k_node(count: i64) -> Node {
    let schema = numbers_schema();
    let by_k = vec![PhysicalSortExpr {
        expr: col("k", &schema).expect("k"),
        options: SortOptions::default(),
    }];
    let sort = ExternalSort::try_new(by_k, schema.clone()).expect("a sort");
    let source = BatchSource::new(schema, scrambled(count, 1000));
    Node::new(Box::new(sort), vec![Node::leaf(Box::new(source))])
}

#[test]
fn rows_with_the_same_keys_keep_their_order_of_arrival_whatever_the_passes_of_the_merge() {
    let (in_memory, _) = run_with(&env(), &mut sort_by_k_node(30_000), Some(97));
    // A limit so small that the merge takes two runs at a time, in several rounds over the runs on disk.
    let small = env().with_operator_memory_limit(64 << 10);
    let mut driver = Driver::with_units(&small, 997);
    let spilled = driver.run(&mut sort_by_k_node(30_000)).expect("the run ends");
    assert!(driver.store.written_bytes > 0, "nothing was spilled");
    assert_eq!(driver.store.open_files(), 0, "the runs are removed once merged");
    assert_eq!(ints(&in_memory, 0), arrival_order_by_k(30_000));
    assert_eq!(ints(&spilled, 0), arrival_order_by_k(30_000));
}

fn topk_node(batches: Vec<RecordBatch>, k: usize) -> Node {
    let schema = numbers_schema();
    let topk = TopK::try_new(by_k_then_n_desc(&schema), schema.clone(), k).expect("a top-k");
    Node::new(Box::new(topk), vec![Node::leaf(Box::new(BatchSource::new(schema, batches)))])
}

#[test]
fn a_top_k_gives_the_first_rows_of_the_order() {
    let (out, _) = run_with(&env(), &mut topk_node(scrambled(100_000, 1024), 25), Some(97));
    assert_eq!(ints(&out, 0), expected(100_000)[..25].to_vec());
    assert_contract("top-k", || topk_node(scrambled(10_000, 500), 1500));
}

#[test]
fn a_top_k_keeps_only_the_rows_of_its_limit_within_a_small_memory() {
    // A million rows through 128 KiB: the heap holds ten rows and the batches it refers to are let go.
    let env = env().with_operator_memory_limit(128 << 10);
    let mut driver = Driver::with_units(&env, 4096);
    let out = driver.run(&mut topk_node(scrambled(1_000_000, 1024), 10)).expect("the run ends");
    assert_eq!(ints(&out, 0), expected(1_000_000)[..10].to_vec());
    assert_eq!(driver.store.written_bytes, 0);
}

#[test]
fn a_top_k_of_none_gives_nothing_and_its_threshold_is_the_worst_row_kept() {
    let (out, _) = run_with(&env(), &mut topk_node(scrambled(1000, 100), 0), None);
    assert_eq!(rows(&out), 0);
    let schema = numbers_schema();
    let mut topk = TopK::try_new(by_k_then_n_desc(&schema), schema.clone(), 3).expect("a top-k");
    assert!(topk.threshold().is_none());
    let env = env();
    let mut inputs = teseladb_sqlexec::operator::Inputs::new(1);
    for batch in scrambled(100, 10) {
        inputs.push(teseladb_sqlexec::operator::InputId(0), batch);
    }
    let mut budget = teseladb_sqlexec::budget::Budget::unlimited();
    let step =
        teseladb_sqlexec::operator::Operator::step(&mut topk, &mut budget, &mut inputs, &env);
    assert!(matches!(step, teseladb_sqlexec::operator::Step::NeedInput(_)));
    assert!(topk.threshold().is_some(), "a full heap has a threshold");
    assert!(topk.retained_rows() <= 100);
}

#[test]
fn a_merge_of_sorted_inputs_gives_one_order_and_stops_at_its_limit() {
    let schema = numbers_schema();
    let sorted_input = |offset: i64| {
        let mut values: Vec<i64> = (0..3000).map(|i| i * 3 + offset).collect();
        values.sort_by_key(|&n| (n % 7, std::cmp::Reverse(n)));
        let batches = values
            .chunks(700)
            .map(|chunk| {
                let n: ArrayRef = Rc::new(Int64Array::from(chunk.to_vec()));
                let k: ArrayRef =
                    Rc::new(Int64Array::from_iter_values(chunk.iter().map(|v| v % 7)));
                let s: ArrayRef =
                    Rc::new(StringArray::from_iter_values(chunk.iter().map(|v| v.to_string())));
                RecordBatch::try_new(numbers_schema(), vec![n, k, s]).expect("a batch")
            })
            .collect();
        Node::leaf(Box::new(BatchSource::new(numbers_schema(), batches)))
    };
    let make = |fetch| {
        let merge = SortedMerge::try_new(by_k_then_n_desc(&schema), schema.clone(), 3, fetch)
            .expect("a merge");
        Node::new(Box::new(merge), vec![sorted_input(0), sorted_input(1), sorted_input(2)])
    };
    let (out, _) = run_with(&env(), &mut make(None), Some(13));
    assert_eq!(ints(&out, 0), expected(9000));
    assert_contract("merge of inputs", || make(None));
    let (out, _) = run_with(&env(), &mut make(Some(1500)), Some(13));
    assert_eq!(ints(&out, 0), expected(9000)[..1500].to_vec());
}
