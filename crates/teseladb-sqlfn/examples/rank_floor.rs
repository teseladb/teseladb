//! What `rank` costs, a row in nanoseconds (025 campaign, 0.3.0).
//!
//! The function alone, as the window operator asks it for the rows of a partition that come in batches: a
//! million rows sorted by an amount from the largest and an identifier, a hundred thousand amounts, so that ten
//! rows share each rank. Row by row, as a function without a way to give rows at once is asked, each rank is a
//! list of scalars read from the columns, compared with the list of the row before and boxed, and the ranks of a
//! batch are put together from their scalars: 14 % of the CPU of a window of ten million rows in the node
//! (profiled pass `t1-all`). At once, the runs of rows with the same values are found over the columns.
//!
//! ```text
//! cargo run --release -p teseladb-sqlfn --example rank_floor
//! ```

use std::rc::Rc;
use std::time::Instant;

use teseladb_columns::array::{Array, ArrayRef, Float64Array, Int64Array, UInt64Array};
use teseladb_sqlfn::window::rank::Rank;
use teseladb_sqlplan::common::ScalarValue;
use teseladb_sqlplan::expr::WindowUDFImpl;
use teseladb_sqlplan::function_args::window::partition::PartitionEvaluatorArgs;

const ROWS: usize = 1_000_000;
const BATCH_ROWS: usize = 8192;
const PEERS: usize = 10;

/// The sum of the ranks `ranks`, which every way must agree on.
fn sum(ranks: &ArrayRef) -> u64 {
    let ranks = ranks.as_any().downcast_ref::<UInt64Array>().expect("ranks are numbers");
    ranks.values().iter().sum()
}

fn main() {
    let amounts: ArrayRef = Rc::new(Float64Array::from_iter_values(
        (0..ROWS).map(|row| -((row / PEERS) as f64) / 100.0),
    ));
    let ids: ArrayRef = Rc::new(Int64Array::from_iter_values((0..ROWS).map(|row| row as i64)));
    // The rank is by the amount alone: the identifier would leave every row with a rank of its own.
    let values = [amounts, Rc::clone(&ids)];
    let by_amount = &values[..1];
    println!("{ROWS} rows in batches of {BATCH_ROWS}, the fastest of three runs");
    for (name, columns) in [
        ("by an amount, ten rows a rank", by_amount),
        ("by an amount and an identifier", &values[..]),
    ] {
        let mut by_row = f64::MAX;
        let mut at_once = f64::MAX;
        let mut sums = (0, 0);
        for _ in 0..3 {
            let mut evaluator = Rank::basic()
                .partition_evaluator(PartitionEvaluatorArgs::default())
                .expect("an evaluator");
            let start = Instant::now();
            let mut total = 0;
            for first in (0..ROWS).step_by(BATCH_ROWS) {
                let scalars: Vec<ScalarValue> = (first..(first + BATCH_ROWS).min(ROWS))
                    .map(|row| evaluator.evaluate(columns, &(row..row + 1)).expect("a rank"))
                    .collect();
                total += sum(&ScalarValue::iter_to_array(scalars).expect("the ranks of a batch"));
            }
            by_row = by_row.min(start.elapsed().as_nanos() as f64 / ROWS as f64);
            sums.0 = total;

            let mut evaluator = Rank::basic()
                .partition_evaluator(PartitionEvaluatorArgs::default())
                .expect("an evaluator");
            let start = Instant::now();
            let mut total = 0;
            for first in (0..ROWS).step_by(BATCH_ROWS) {
                let rows = first..(first + BATCH_ROWS).min(ROWS);
                let ranks = evaluator.evaluate_rows(columns, rows).expect("the ranks of a batch");
                total += sum(&ranks.expect("rank gives rows at once"));
            }
            at_once = at_once.min(start.elapsed().as_nanos() as f64 / ROWS as f64);
            sums.1 = total;
        }
        assert_eq!(sums.0, sums.1, "the two ways give the same ranks");
        println!("   {name:<34} row by row {by_row:7.2} ns a row   at once {at_once:6.2} ns a row");
    }
}
