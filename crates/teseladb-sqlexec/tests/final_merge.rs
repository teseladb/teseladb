//! The final merge at the coordinator (025 FR-053): the sorted runs of the partitions are merged in steps that
//! resume, and the merge stops asking its inputs once it has the rows of its limit.

mod common;

use std::cell::Cell;
use std::collections::VecDeque;
use std::rc::Rc;

use common::*;
use teseladb_columns::array::{ArrayRef, Int64Array, StringArray};
use teseladb_columns::datatypes::SchemaRef;
use teseladb_columns::record_batch::RecordBatch;
use teseladb_columns::schema::SortOptions;
use teseladb_sqlexec::budget::Budget;
use teseladb_sqlexec::driver::Node;
use teseladb_sqlexec::operator::{Batch, Inputs, Operator, StatementEnv, Step};
use teseladb_sqlexec::physical_expr::expressions::col;
use teseladb_sqlexec::sort::SortedMerge;
use teseladb_sqlplan::physical_common::sort_expr::PhysicalSortExpr;

/// A sorted run of one partition that counts the batches it gave.
#[derive(Debug)]
struct CountingRun {
    batches: VecDeque<Batch>,
    given: Rc<Cell<usize>>,
}

impl Operator for CountingRun {
    fn step(&mut self, budget: &mut Budget, _input: &mut Inputs, _env: &StatementEnv) -> Step {
        budget.charge_units(1);
        match self.batches.pop_front() {
            Some(batch) => {
                self.given.set(self.given.get() + 1);
                Step::Output(batch)
            }
            None => Step::Done,
        }
    }

    fn schema(&self) -> SchemaRef {
        numbers_schema()
    }

    fn inputs(&self) -> usize {
        0
    }

    fn name(&self) -> &'static str {
        "CountingRun"
    }
}

/// `partitions` runs of the numbers `p, p + partitions, ...` below `count`, each sorted by `n`.
fn runs(partitions: i64, count: i64, given: &Rc<Cell<usize>>) -> Vec<Node> {
    (0..partitions)
        .map(|partition| {
            let mine: Vec<i64> = (partition..count).step_by(partitions as usize).collect();
            let n: ArrayRef = Rc::new(Int64Array::from(mine.clone()));
            let k: ArrayRef = Rc::new(Int64Array::from_iter_values(mine.iter().map(|v| v % 7)));
            let s: ArrayRef =
                Rc::new(StringArray::from_iter_values(mine.iter().map(|v| v.to_string())));
            let run = RecordBatch::try_new(numbers_schema(), vec![n, k, s]).expect("a run");
            let batches = (0..run.num_rows())
                .step_by(100)
                .map(|at| run.slice(at, 100.min(run.num_rows() - at)))
                .collect();
            Node::leaf(Box::new(CountingRun { batches, given: Rc::clone(given) }))
        })
        .collect()
}

fn merge(partitions: i64, count: i64, fetch: Option<usize>, given: &Rc<Cell<usize>>) -> Node {
    let schema = numbers_schema();
    let keys = vec![PhysicalSortExpr {
        expr: col("n", &schema).expect("n"),
        options: SortOptions::default(),
    }];
    let op = SortedMerge::try_new(keys, schema, partitions as usize, fetch).expect("a merge");
    Node::new(Box::new(op), runs(partitions, count, given))
}

#[test]
fn the_final_merge_gives_one_order_from_the_runs_of_the_partitions() {
    let given = Rc::new(Cell::new(0));
    let (out, _) = run_with(&env(), &mut merge(8, 4000, None, &given), Some(5));
    assert_eq!(ints(&out, 0), (0..4000).map(Some).collect::<Vec<_>>());
}

#[test]
fn the_final_merge_resumes_where_a_step_stopped() {
    let given = Rc::new(Cell::new(0));
    assert_contract("final merge", || merge(4, 2000, None, &given));
}

#[test]
fn the_final_merge_stops_once_it_has_the_rows_of_its_limit() {
    let given = Rc::new(Cell::new(0));
    let (out, _) = run_with(&env(), &mut merge(4, 40_000, Some(10), &given), Some(97));
    assert_eq!(ints(&out, 0), (0..10).map(Some).collect::<Vec<_>>());
    // Each partition gave its first run of 100 rows, and nothing more was asked for.
    assert_eq!(given.get(), 4, "the merge read {} batches", given.get());
}
