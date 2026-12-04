//! Allocations of a merge of sorted runs (025 FR-033): what giving a batch costs must not grow with the runs merged.
//! A sort merges the hundreds of runs it holds in memory, and each batch the merge gave copied the current batch of
//! every run to renumber its slots: as many copies as runs for every thousand rows, 6.7 % of the node's CPU in a
//! window over ten million rows beside the 9.1 % of putting the batch together (025 campaign, profiled pass t2-all:
//! `Merger::flush` 15.8 %, `interleave_record_batch` 9.1 %).

// The counting allocator wraps the system's, as in the storage's `scan_allocations.rs`.
#![allow(unsafe_code)]

mod common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::rc::Rc;

use common::*;
use teseladb_columns::array::{ArrayRef, Int64Array, StringArray};
use teseladb_columns::record_batch::RecordBatch;
use teseladb_columns::schema::SortOptions;
use teseladb_sqlexec::budget::Budget;
use teseladb_sqlexec::operator::Inputs;
use teseladb_sqlexec::physical_expr::expressions::col;
use teseladb_sqlexec::sort::keys::{SortKeys, sort_batch};
use teseladb_sqlexec::sort::merge::{MergeStep, Merger, RunSource};
use teseladb_sqlplan::physical_common::sort_expr::PhysicalSortExpr;

/// Counts the allocations of the thread that asks for them.
struct Counting;

thread_local! {
    static ALLOCATIONS: Cell<u64> = const { Cell::new(0) };
}

// SAFETY: every call goes to the system allocator unchanged; the count is a thread-local cell that allocates
// nothing.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.with(|c| c.set(c.get() + 1));
        // SAFETY: the caller's contract, passed on.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the caller's contract, passed on.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        ALLOCATIONS.with(|c| c.set(c.get() + 1));
        // SAFETY: the caller's contract, passed on.
        unsafe { System.realloc(ptr, layout, size) }
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

fn allocations() -> u64 {
    ALLOCATIONS.with(Cell::get)
}

/// `runs` runs of `rows` rows each, every key another number, each run sorted.
fn sorted_runs(runs: i64, rows: i64) -> (Rc<SortKeys>, Vec<RunSource>) {
    let schema = numbers_schema();
    let exprs = vec![PhysicalSortExpr {
        expr: col("n", &schema).expect("n"),
        options: SortOptions::default(),
    }];
    let keys = SortKeys::try_new(exprs, &schema).expect("the keys");
    let count = runs * rows;
    let sources = (0..runs)
        .map(|run| {
            // Run `run` holds the numbers that are `run` more than a multiple of `runs`: the merge takes a row of
            // each run in turn.
            let numbers: Vec<i64> = (0..rows).map(|row| row * runs + run).collect();
            let n: ArrayRef = Rc::new(Int64Array::from(numbers.clone()));
            let k: ArrayRef = Rc::new(Int64Array::from_iter_values(numbers.iter().map(|v| v % 7)));
            let s: ArrayRef =
                Rc::new(StringArray::from_iter_values(numbers.iter().map(|v| v.to_string())));
            let batch = RecordBatch::try_new(numbers_schema(), vec![n, k, s]).expect("a batch");
            RunSource::Memory([sort_batch(&keys, &batch).expect("a run")].into())
        })
        .collect();
    assert_eq!(count, runs * rows);
    (keys, sources)
}

/// The allocations of merging `runs` runs of 4,096 rows each into batches of 1,024 rows, for each batch given.
fn allocations_for_each_batch(runs: i64) -> u64 {
    let (keys, sources) = sorted_runs(runs, 4096);
    let mut merger = Merger::new(keys, None, numbers_schema(), sources, 1024, None);
    let mut inputs = Inputs::new(0);
    let before = allocations();
    let mut batches = 0;
    loop {
        match merger.step(&mut Budget::new(1 << 20), &mut inputs).expect("a step") {
            MergeStep::Batch(batch) => {
                assert_eq!(batch.num_rows(), 1024);
                batches += 1;
            }
            MergeStep::Yield => {}
            MergeStep::Done => break,
            other => panic!("a merge of runs in memory asked for {other:?}"),
        }
    }
    assert_eq!(batches, runs as u64 * 4);
    (allocations() - before) / batches
}

#[test]
fn giving_a_batch_of_a_merge_allocates_the_same_whatever_the_runs_it_merges() {
    let of_few = allocations_for_each_batch(4);
    let of_many = allocations_for_each_batch(256);
    // A batch of many runs gathers its rows from more batches, and a run that ends is let go: a few more
    // allocations for each batch, not one for each run.
    assert!(
        of_many <= of_few + 32,
        "{of_many} allocations for each batch of 256 runs, {of_few} for each of 4"
    );
}
