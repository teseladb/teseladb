//! The tests of the convolution and pooling operators (026 T253, FR-117, FR-128): the original's tests, translated one
//! file each with its name (`pool_op_test.cc`), and after them every kernel of `import/runtime-ops.tsv` at the first
//! and last opset of its range for each type.

use teseladb_infer::tensor::Element;

use crate::tests::support::{LATEST_OPSET, OpTester};

/// The first opset of the standard domain whose schemas the executor has: a range that starts before it runs from it.
const FIRST_SCHEMA_OPSET: i64 = 7;

/// The first and the last opset of a range.
fn opsets(since: i64, until: Option<i64>) -> [i64; 2] {
    [since.max(FIRST_SCHEMA_OPSET), until.unwrap_or(LATEST_OPSET)]
}

/// `[[1, 2], [3, 4]]` pooled by `op` with a kernel of `2 × 2` (none for a global pooling) into `expected`.
fn pool_case<T: Element>(op: &'static str, opset: i64, of: fn(f64) -> T, expected: f64) {
    let mut test = OpTester::with_opset(op, opset);
    if !op.starts_with("Global") {
        test.add_attribute_ints("kernel_shape", &[2, 2]);
    }
    if op.ends_with("LpPool") {
        test.add_attribute_int("p", 2);
    }
    test.add_input::<T>(&[1, 1, 2, 2], &[of(1.0), of(2.0), of(3.0), of(4.0)]);
    test.add_output::<T>(&[1, 1, 1, 1], &[of(expected)]).run();
}

#[test]
fn every_pooling_kernel_runs_at_the_first_and_last_opset_of_its_range_for_each_type() {
    let lp = 30f64.sqrt();
    for (since, until) in [(7, Some(9)), (10, Some(10)), (11, Some(18)), (19, Some(21)), (22, None)]
    {
        for opset in opsets(since, until) {
            pool_case::<f32>("AveragePool", opset, |v| v as f32, 2.5);
        }
    }
    for opset in opsets(1, Some(7)) {
        pool_case::<f32>("MaxPool", opset, |v| v as f32, 4.0);
    }
    for opset in opsets(8, Some(11)) {
        pool_case::<f32>("MaxPool", opset, |v| v as f32, 4.0);
        pool_case::<f64>("MaxPool", opset, |v| v, 4.0);
    }
    for (since, until) in [(12, Some(21)), (22, None)] {
        for opset in opsets(since, until) {
            pool_case::<f32>("MaxPool", opset, |v| v as f32, 4.0);
            pool_case::<f64>("MaxPool", opset, |v| v, 4.0);
            pool_case::<i8>("MaxPool", opset, |v| v as i8, 4.0);
            pool_case::<u8>("MaxPool", opset, |v| v as u8, 4.0);
        }
    }
    for (since, until) in [(2, Some(10)), (11, Some(17)), (18, Some(21)), (22, None)] {
        for opset in opsets(since, until) {
            pool_case::<f32>("LpPool", opset, |v| v as f32, lp);
        }
    }
    // The original registers GlobalLpPool from opset 2 with no end, and a kernel with no end takes only the schema of
    // its first opset: the schema of opset 22 has no kernel, so the range runs to opset 21.
    for opset in opsets(2, Some(21)) {
        pool_case::<f32>("GlobalLpPool", opset, |v| v as f32, lp);
    }
    for (since, until) in [(1, Some(21)), (22, None)] {
        for opset in opsets(since, until) {
            pool_case::<f32>("GlobalAveragePool", opset, |v| v as f32, 2.5);
            pool_case::<f32>("GlobalMaxPool", opset, |v| v as f32, 4.0);
        }
    }
}

mod constant_inputs;
mod conv_op;
mod conv_transpose_op;
mod pool_op;
