//! The tests of the reductions and the cumulative operators (026 T247, FR-117, FR-128): the original's tests,
//! translated one file each with its name (`reduction_ops_test.cc` with its cases of `reduction_test_cases.inl`,
//! `cumsum_test.cc` and `cumprod_test.cc`), and after them every kernel of `import/runtime-ops.tsv` at the first and
//! last opset of its range for each type.

use teseladb_infer::tensor::Element;

use crate::tests::miri_sample::Sample;
use crate::tests::support::{LATEST_OPSET, OpTester};

/// The first opset of the standard domain whose schemas the executor has: a range that starts before it runs from it.
const FIRST_SCHEMA_OPSET: i64 = 7;

/// The first and the last opset of a range.
fn opsets(since: i64, until: Option<i64>) -> [i64; 2] {
    [since.max(FIRST_SCHEMA_OPSET), until.unwrap_or(LATEST_OPSET)]
}

/// A reduction of `[[1, 2], [3, 4]]` over its last axis at `opset`, the axes as the attribute or the input the
/// operator takes there, against `expected`.
fn reduce_case<T: Element>(op: &'static str, opset: i64, of: fn(i64) -> T, expected: [T; 2]) {
    let axes_input = opset >= if op == "ReduceSum" { 13 } else { 18 };
    let mut test = OpTester::with_opset(op, opset);
    test.add_attribute_int("keepdims", 0);
    if !axes_input {
        test.add_attribute_ints("axes", &[1]);
    }
    test.add_input::<T>(&[2, 2], &[of(1), of(2), of(3), of(4)]);
    if axes_input {
        test.add_input::<i64>(&[1], &[1]);
    }
    test.add_output::<T>(&[2], &expected).run();
}

fn arg_case<T: Element>(op: &'static str, opset: i64, of: fn(i64) -> T) {
    let mut test = OpTester::with_opset(op, opset);
    test.add_attribute_int("axis", 1);
    test.add_input::<T>(&[2, 2], &[of(1), of(2), of(4), of(3)]);
    let expected = if op == "ArgMax" { [1, 0] } else { [0, 1] };
    test.add_output::<i64>(&[2, 1], &expected).run();
}

fn cumulative_case<T: Element>(op: &'static str, opset: i64, of: fn(i64) -> T) {
    let mut test = OpTester::with_opset(op, opset);
    test.add_input::<T>(&[3], &[of(1), of(2), of(3)]).add_input::<i32>(&[], &[0]);
    let expected = if op == "CumSum" { [of(1), of(3), of(6)] } else { [of(1), of(2), of(6)] };
    test.add_output::<T>(&[3], &expected).run();
}

/// The expected values of each reduction of `[[1, 2], [3, 4]]` over the last axis, as int64 for every type: the
/// floats' logarithms and roots are checked with their own types below.
const INTEGER_RESULTS: &[(&str, [i64; 2])] = &[
    ("ReduceL1", [3, 7]),
    ("ReduceL2", [2, 5]),
    ("ReduceLogSum", [1, 1]),
    ("ReduceLogSumExp", [2, 4]),
    ("ReduceMax", [2, 4]),
    ("ReduceMean", [1, 3]),
    ("ReduceMin", [1, 3]),
    ("ReduceProd", [2, 12]),
    ("ReduceSum", [3, 7]),
    ("ReduceSumSquare", [5, 25]),
];

/// The same reductions in double, the original's float formulas.
fn float_results(op: &str) -> [f64; 2] {
    match op {
        "ReduceL2" => [5f64.sqrt(), 25f64.sqrt()],
        "ReduceLogSum" => [3f64.ln(), 7f64.ln()],
        "ReduceLogSumExp" => [2.0 + (1.0 + (-1f64).exp()).ln(), 4.0 + (1.0 + (-1f64).exp()).ln()],
        "ReduceMean" => [1.5, 3.5],
        other => INTEGER_RESULTS
            .iter()
            .find(|(o, _)| *o == other)
            .map(|(_, r)| r.map(|v| v as f64))
            .expect("op"),
    }
}

/// The version ranges of each reduction in import/runtime-ops.tsv, with the 8-bit and boolean types where they start.
fn ranges(op: &str) -> Vec<(i64, Option<i64>)> {
    match op {
        "ReduceSum" => vec![(1, Some(10)), (11, Some(12)), (13, None)],
        "ReduceMax" | "ReduceMin" => {
            vec![
                (1, Some(10)),
                (11, Some(11)),
                (12, Some(12)),
                (13, Some(17)),
                (18, Some(19)),
                (20, None),
            ]
        }
        _ => vec![(1, Some(10)), (11, Some(12)), (13, Some(17)), (18, None)],
    }
}

/// Under Miri, every this many kernels of the sweep run.
const SWEEP_MIRI_STRIDE: usize = 23;

#[test]
fn every_kernel_of_the_family_runs_at_the_first_and_last_opset_of_its_range_for_each_type() {
    let mut cases = Sample::new(SWEEP_MIRI_STRIDE);
    for &(op, ints) in INTEGER_RESULTS {
        let floats = float_results(op);
        for (since, until) in ranges(op) {
            for opset in opsets(since, until) {
                if cases.next() {
                    reduce_case::<f32>(op, opset, |v| v as f32, floats.map(|v| v as f32));
                }
                if cases.next() {
                    reduce_case::<f64>(op, opset, |v| v as f64, floats);
                }
                if cases.next() {
                    reduce_case::<i32>(op, opset, |v| v as i32, ints.map(|v| v as i32));
                }
                if cases.next() {
                    reduce_case::<i64>(op, opset, |v| v, ints);
                }
                if (op == "ReduceMax" || op == "ReduceMin") && since >= 12 {
                    if cases.next() {
                        reduce_case::<i8>(op, opset, |v| v as i8, ints.map(|v| v as i8));
                    }
                    if cases.next() {
                        reduce_case::<u8>(op, opset, |v| v as u8, ints.map(|v| v as u8));
                    }
                }
                if (op == "ReduceMax" || op == "ReduceMin") && since >= 20 && cases.next() {
                    let expected = if op == "ReduceMax" { [true, true] } else { [false, true] };
                    reduce_case::<bool>(op, opset, |v| v != 1, expected);
                }
            }
        }
    }
    for op in ["ArgMax", "ArgMin"] {
        for (since, until) in [(1, Some(10)), (11, Some(12)), (13, None)] {
            for opset in opsets(since, until) {
                if cases.next() {
                    arg_case::<f32>(op, opset, |v| v as f32);
                }
                if cases.next() {
                    arg_case::<f64>(op, opset, |v| v as f64);
                }
                if cases.next() {
                    arg_case::<i8>(op, opset, |v| v as i8);
                }
                if cases.next() {
                    arg_case::<u8>(op, opset, |v| v as u8);
                }
                if cases.next() {
                    arg_case::<i32>(op, opset, |v| v as i32);
                }
                if cases.next() {
                    arg_case::<i64>(op, opset, |v| v);
                }
            }
        }
    }
    for (since, until) in [(11, Some(13)), (14, None)] {
        for opset in opsets(since, until) {
            if cases.next() {
                cumulative_case::<f32>("CumSum", opset, |v| v as f32);
            }
            if cases.next() {
                cumulative_case::<f64>("CumSum", opset, |v| v as f64);
            }
            if cases.next() {
                cumulative_case::<i32>("CumSum", opset, |v| v as i32);
            }
            if cases.next() {
                cumulative_case::<i64>("CumSum", opset, |v| v);
            }
        }
    }
    for opset in opsets(26, None) {
        if cases.next() {
            cumulative_case::<f32>("CumProd", opset, |v| v as f32);
        }
        if cases.next() {
            cumulative_case::<f64>("CumProd", opset, |v| v as f64);
        }
        if cases.next() {
            cumulative_case::<i32>("CumProd", opset, |v| v as i32);
        }
        if cases.next() {
            cumulative_case::<i64>("CumProd", opset, |v| v);
        }
        if cases.next() {
            cumulative_case::<u32>("CumProd", opset, |v| v as u32);
        }
        if cases.next() {
            cumulative_case::<u64>("CumProd", opset, |v| v as u64);
        }
    }
    // The runs of the sweep: one per kernel, opset and type.
    assert_eq!(cases.offered(), 480);
}

#[test]
fn arg_max_and_arg_min_fail_with_an_axis_outside_the_rank() {
    for op in ["ArgMax", "ArgMin"] {
        let mut test = OpTester::with_opset(op, 13);
        test.add_attribute_int("axis", 2);
        test.add_input::<f32>(&[2, 2], &[0.0, 1.0, 2.0, 3.0]);
        test.add_output::<i64>(&[2, 1], &[1, 1]);
        test.run_expect_failure("axis 2 is not in valid range [-2,1]");
    }
}

mod aggregators;
mod cumprod;
mod cumsum;
mod reduction;
mod split;
mod variation;
