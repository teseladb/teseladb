//! What it costs to know that a column of floats has nothing to normalize, a value in nanoseconds (025 campaign,
//! 0.3.0).
//!
//! Every comparison and every grouping of floats normalizes its columns first, so that the two zeros are one
//! value, and nearly no column has a negative zero: what is paid is the look that says so. A join whose condition
//! compares a float of a million rows with the bounds of ten ranges looks at twenty million values, and the look
//! was 10 % of its CPU in the node (profiled pass `t1-all`).
//!
//! ```text
//! cargo run --release -p teseladb-sqlplan --example normalize_floor
//! ```

use std::rc::Rc;
use std::time::Instant;

use teseladb_columns::array::{ArrayRef, Float64Array};
use teseladb_sqlplan::common::float_semantics::normalize_floats;

const ROWS: usize = 8192;
const BATCHES: usize = 20_000;

fn main() {
    let plain: ArrayRef =
        Rc::new(Float64Array::from_iter_values((0..ROWS).map(|row| row as f64 / 100.0)));
    let with_zero: ArrayRef = Rc::new(Float64Array::from_iter_values(
        (0..ROWS).map(|row| if row == ROWS - 1 { -0.0 } else { row as f64 / 100.0 }),
    ));
    println!("{BATCHES} columns of {ROWS} floats, the fastest of three runs");
    for (name, column) in
        [("nothing to normalize", &plain), ("a negative zero at the end", &with_zero)]
    {
        let mut best = f64::MAX;
        let mut same = 0;
        for _ in 0..3 {
            let start = Instant::now();
            same = 0;
            for _ in 0..BATCHES {
                let normalized = normalize_floats(std::hint::black_box(column));
                same += usize::from(Rc::ptr_eq(&normalized, column));
            }
            best = best.min(start.elapsed().as_nanos() as f64 / (ROWS * BATCHES) as f64);
        }
        println!(
            "   {name:<28} {best:6.3} ns a value   {same} of {BATCHES} columns given as they came"
        );
    }
}
