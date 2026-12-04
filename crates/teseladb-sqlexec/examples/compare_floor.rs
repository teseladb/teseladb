//! What comparing a column with a value costs, a value in nanoseconds (025 campaign, 0.3.0).
//!
//! The comparison of a column of ten million numbers with one value, in batches as an operator has them: as the
//! expressions of a statement ask for it (`apply_cmp`, which first looks for the zeros below zero of a column of
//! floats), the kernel alone, and a loop that compares each number as the processor does and writes one bit for
//! it. A join without an equality asks twenty such comparisons of each of its left rows against ten ranges:
//! evaluating them was 44.5 % of its CPU (profiled pass `g9-all`).
//!
//! ```text
//! cargo run --release -p teseladb-sqlexec --example compare_floor
//! ```

use std::rc::Rc;
use std::time::Instant;

use teseladb_columns::array::{Array, ArrayRef, BooleanArray, Float64Array, Int64Array, Scalar};
use teseladb_columns::buffer::BooleanBuffer;
use teseladb_columns::compute::kernels::cmp::lt;
use teseladb_sqlplan::common::ScalarValue;
use teseladb_sqlplan::expr_common::columnar_value::ColumnarValue;
use teseladb_sqlplan::expr_common::operator::Operator;
use teseladb_sqlplan::physical_common::datum::apply_cmp;

const VALUES: usize = 10_000_000;
const BATCH_ROWS: usize = 8192;

/// 64 well mixed bits from a number.
fn mix(x: u64) -> u64 {
    let x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    let x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

/// Runs `compare` over every batch, five times, and says what a value took in the fastest.
fn measure(name: &str, batches: &[ArrayRef], compare: impl Fn(&ArrayRef) -> usize) {
    let mut best = f64::MAX;
    let mut under = 0;
    for _ in 0..5 {
        let start = Instant::now();
        under = batches.iter().map(&compare).sum();
        best = best.min(start.elapsed().as_nanos() as f64 / VALUES as f64);
    }
    println!("   {name:<44} {best:6.2} ns a value   {under} under");
}

fn main() {
    let ranges = || {
        (0..VALUES as u64)
            .step_by(BATCH_ROWS)
            .map(|start| start..(start + BATCH_ROWS as u64).min(VALUES as u64))
    };
    let floats: Vec<ArrayRef> = ranges()
        .map(|rows| -> ArrayRef {
            Rc::new(Float64Array::from_iter_values(rows.map(|n| (mix(n) % 100_000) as f64 / 100.0)))
        })
        .collect();
    let integers: Vec<ArrayRef> = ranges()
        .map(|rows| -> ArrayRef {
            Rc::new(Int64Array::from_iter_values(rows.map(|n| (mix(n) % 100_000) as i64)))
        })
        .collect();
    println!("{VALUES} values in batches of {BATCH_ROWS}, the fastest of five runs");
    let trues = |answer: ColumnarValue| match answer {
        ColumnarValue::Array(array) => {
            array.as_any().downcast_ref::<BooleanArray>().map_or(0, BooleanArray::true_count)
        }
        ColumnarValue::Scalar(_) => 0,
    };
    let half = ColumnarValue::Scalar(ScalarValue::Float64(Some(500.0)));
    measure("a float under a value, as an expression", &floats, |batch| {
        let column = ColumnarValue::Array(Rc::clone(batch));
        trues(apply_cmp(Operator::Lt, &column, &half).expect("compared"))
    });
    let value = Scalar::new(Float64Array::from(vec![500.0]));
    measure("a float under a value, the kernel alone", &floats, |batch| {
        lt(&batch.as_ref(), &value).expect("compared").true_count()
    });
    measure("a float under a value, as the processor has it", &floats, |batch| {
        let values = batch.as_any().downcast_ref::<Float64Array>().expect("floats").values();
        BooleanBuffer::collect_bool(values.len(), |at| values[at] < 500.0).count_set_bits()
    });
    let whole = ColumnarValue::Scalar(ScalarValue::Int64(Some(50_000)));
    measure("an integer under a value, as an expression", &integers, |batch| {
        let column = ColumnarValue::Array(Rc::clone(batch));
        trues(apply_cmp(Operator::Lt, &column, &whole).expect("compared"))
    });
}
