//! The tests of the index-selection operators (026 T245, FR-117, FR-122, FR-128): the original's tests of each
//! operator, translated one file each with its name, and after them an index or an axis out of its range in each
//! operator, which fails the job with the original's reason. NonZero takes neither an index nor an axis. ArgMax and
//! ArgMin, whose tests and kernels the original keeps with the reductions, are in `reduction`.

use teseladb_infer::tensor::Element;

use crate::tests::miri_sample::Sample;
use crate::tests::support::{LATEST_OPSET, OpTester};

#[test]
fn gather_fails_with_an_index_outside_its_axis() {
    let mut test = OpTester::with_opset("Gather", 13);
    test.add_attribute_int("axis", 1);
    test.add_input::<f32>(&[2, 3], &[0.0, 1.0, 2.0, 3.0, 4.0, 5.0]);
    test.add_input::<i64>(&[1], &[3]);
    test.add_output::<f32>(&[2, 1], &[0.0, 0.0]);
    test.run_expect_failure(
        "indices element out of data bounds, idx=3 must be within the inclusive range [-3,2]",
    );
}

#[test]
fn gather_elements_fails_with_an_index_outside_its_axis() {
    let mut test = OpTester::with_opset("GatherElements", 13);
    test.add_attribute_int("axis", 0);
    test.add_input::<f32>(&[2, 2], &[0.0, 1.0, 2.0, 3.0]);
    test.add_input::<i64>(&[1, 2], &[0, -3]);
    test.add_output::<f32>(&[1, 2], &[0.0, 0.0]);
    test.run_expect_failure("GatherElements op: Out of range value in index tensor");
}

#[test]
fn gather_nd_fails_with_an_index_outside_its_axis() {
    let mut test = OpTester::with_opset("GatherND", 13);
    test.add_input::<f32>(&[2, 2], &[0.0, 1.0, 2.0, 3.0]);
    test.add_input::<i64>(&[1, 2], &[0, 2]);
    test.add_output::<f32>(&[1], &[0.0]);
    test.run_expect_failure("invalid index found, index = 2");
}

#[test]
fn scatter_elements_fails_with_an_index_outside_its_axis() {
    for (op, opset) in [("Scatter", 9), ("ScatterElements", 18)] {
        let mut test = OpTester::with_opset(op, opset);
        test.add_attribute_int("axis", 1);
        test.add_input::<f32>(&[1, 3], &[0.0, 1.0, 2.0]);
        test.add_input::<i64>(&[1, 1], &[-4]);
        test.add_input::<f32>(&[1, 1], &[5.0]);
        test.add_output::<f32>(&[1, 3], &[0.0, 1.0, 2.0]);
        test.run_expect_failure(
            "indices element out of data bounds, idx=-4 must be within the inclusive range [-3,2]",
        );
    }
}

#[test]
fn scatter_nd_fails_with_an_index_outside_its_axis() {
    let mut test = OpTester::with_opset("ScatterND", 18);
    test.add_input::<f32>(&[4], &[0.0, 1.0, 2.0, 3.0]);
    test.add_input::<i64>(&[1, 1], &[4]);
    test.add_input::<f32>(&[1], &[5.0]);
    test.add_output::<f32>(&[4], &[0.0, 1.0, 2.0, 3.0]);
    test.run_expect_failure("invalid indice found, indice = 4");
}

#[test]
fn tensor_scatter_fails_with_a_write_index_past_the_cache() {
    let mut test = OpTester::with_opset("TensorScatter", 24);
    test.add_input::<f32>(&[1, 2, 1], &[0.0, 1.0]);
    test.add_input::<f32>(&[1, 1, 1], &[5.0]);
    test.add_input::<i64>(&[1], &[2]);
    test.add_output::<f32>(&[1, 2, 1], &[0.0, 1.0]);
    test.run_expect_failure(
        "TensorScatter linear mode: write_indices[0] + sequence_length (2 + 1) exceeds max_sequence_length (2)",
    );
}

#[test]
fn compress_fails_with_an_axis_outside_the_rank() {
    let mut test = OpTester::with_opset("Compress", 11);
    test.add_attribute_int("axis", 2);
    test.add_input::<f32>(&[2, 2], &[0.0, 1.0, 2.0, 3.0]);
    test.add_input::<bool>(&[1], &[true]);
    test.add_output::<f32>(&[1, 2], &[0.0, 1.0]);
    test.run_expect_failure("axis 2 is not in valid range [-2,1]");
}

#[test]
fn top_k_fails_with_an_axis_outside_the_rank_and_a_k_past_its_axis() {
    let mut test = OpTester::with_opset("TopK", 11);
    test.add_attribute_int("axis", 2);
    test.add_input::<f32>(&[2, 2], &[0.0, 1.0, 2.0, 3.0]);
    test.add_input::<i64>(&[1], &[1]);
    test.add_output::<f32>(&[2, 1], &[1.0, 3.0]).add_output::<i64>(&[2, 1], &[1, 1]);
    test.run_expect_failure("axis 2 is not in valid range [-2,1]");
    let mut test = OpTester::with_opset("TopK", 11);
    test.add_input::<f32>(&[2, 2], &[0.0, 1.0, 2.0, 3.0]);
    test.add_input::<i64>(&[1], &[3]);
    test.add_output::<f32>(&[2, 3], &[0.0; 6]).add_output::<i64>(&[2, 3], &[0; 6]);
    test.run_expect_failure(
        "k argument [3] should not be greater than specified axis dim value [2]",
    );
}

#[test]
fn unique_fails_with_an_axis_outside_the_rank() {
    let mut test = OpTester::with_opset("Unique", 11);
    test.add_attribute_int("axis", -3);
    test.add_input::<f32>(&[2, 2], &[0.0, 1.0, 2.0, 3.0]);
    test.add_output::<f32>(&[2, 2], &[0.0, 1.0, 2.0, 3.0]);
    test.run_expect_failure("axis -3 is not in valid range [-2,1]");
}

// Every kernel of the operators in import/runtime-ops.tsv, each version range at its first and last opset and each
// element type of contracts/graph-runtime.md the original registers.

/// A version range as the original registers it, closed or open at its end.
type Range = (i64, Option<i64>);

/// The first opset of the standard domain whose schemas the executor has: a range that starts before it runs from it.
const FIRST_SCHEMA_OPSET: i64 = 7;

/// The first and the last opset of each range.
fn opsets(ranges: &[Range]) -> Vec<i64> {
    ranges
        .iter()
        .flat_map(|&(since, until)| [since.max(FIRST_SCHEMA_OPSET), until.unwrap_or(LATEST_OPSET)])
        .collect()
}

/// Runs `$case::<T>(opset, conversion)` for each element type, with the conversion of a small integer to it, each one
/// a case of the sweep `$cases` ([`Sample`]).
macro_rules! every_type {
    ($cases:ident, $case:ident, $opset:expr, bool $(, $t:ty)*) => {
        if $cases.next() {
            $case::<bool>($opset, |v| v % 2 != 0);
        }
        every_type!($cases, $case, $opset $(, $t)*);
    };
    ($cases:ident, $case:ident, $opset:expr $(, $t:ty)*) => {
        $(if $cases.next() {
            $case::<$t>($opset, |v| v as $t);
        })*
    };
}

/// Under Miri, every this many kernels of the sweep run.
const SWEEP_MIRI_STRIDE: usize = 23;

fn gather_case<T: Element>(opset: i64, of: fn(i64) -> T) {
    let data: Vec<T> = (0..6).map(of).collect();
    let mut test = OpTester::with_opset("Gather", opset);
    test.add_attribute_int("axis", 1);
    test.add_input::<T>(&[2, 3], &data).add_input::<i32>(&[1], &[2]);
    test.add_output::<T>(&[2, 1], &[of(2), of(5)]).run();
    let mut test = OpTester::with_opset("Gather", opset);
    test.add_input::<T>(&[2, 3], &data).add_input::<i64>(&[1], &[-1]);
    test.add_output::<T>(&[1, 3], &[of(3), of(4), of(5)]).run();
}

fn gather_elements_case<T: Element>(opset: i64, of: fn(i64) -> T) {
    let data: Vec<T> = (0..4).map(of).collect();
    let mut test = OpTester::with_opset("GatherElements", opset);
    test.add_attribute_int("axis", 1);
    test.add_input::<T>(&[2, 2], &data).add_input::<i32>(&[2, 1], &[1, 0]);
    test.add_output::<T>(&[2, 1], &[of(1), of(2)]).run();
    let mut test = OpTester::with_opset("GatherElements", opset);
    test.add_input::<T>(&[2, 2], &data).add_input::<i64>(&[1, 2], &[1, -2]);
    test.add_output::<T>(&[1, 2], &[of(2), of(1)]).run();
}

fn gather_nd_case<T: Element>(opset: i64, of: fn(i64) -> T) {
    let mut test = OpTester::with_opset("GatherND", opset);
    test.add_input::<T>(&[2, 2], &(0..4).map(of).collect::<Vec<T>>());
    test.add_input::<i64>(&[2, 2], &[0, 1, 1, 0]);
    test.add_output::<T>(&[2], &[of(1), of(2)]).run();
}

fn scatter_case<T: Element>(op: &'static str, opset: i64, of: fn(i64) -> T) {
    let mut test = OpTester::with_opset(op, opset);
    test.add_attribute_int("axis", 1);
    test.add_input::<T>(&[1, 3], &[of(0), of(0), of(0)]);
    test.add_input::<i64>(&[1, 2], &[2, -3]).add_input::<T>(&[1, 2], &[of(1), of(3)]);
    test.add_output::<T>(&[1, 3], &[of(3), of(0), of(1)]).run();
}

fn scatter_nd_case<T: Element>(opset: i64, of: fn(i64) -> T) {
    let mut test = OpTester::with_opset("ScatterND", opset);
    test.add_input::<T>(&[3], &[of(0), of(0), of(0)]);
    test.add_input::<i64>(&[1, 1], &[1]).add_input::<T>(&[1], &[of(1)]);
    test.add_output::<T>(&[3], &[of(0), of(1), of(0)]).run();
}

fn tensor_scatter_case<T: Element>(opset: i64, of: fn(i64) -> T) {
    let mut test = OpTester::with_opset("TensorScatter", opset);
    test.add_input::<T>(&[1, 3, 1], &[of(0), of(0), of(0)]);
    test.add_input::<T>(&[1, 1, 1], &[of(1)]).add_input::<i64>(&[1], &[1]);
    test.add_output::<T>(&[1, 3, 1], &[of(0), of(1), of(0)]).run();
}

fn compress_case<T: Element>(opset: i64, of: fn(i64) -> T) {
    let mut test = OpTester::with_opset("Compress", opset);
    test.add_attribute_int("axis", 0);
    test.add_input::<T>(&[3], &[of(0), of(1), of(2)]);
    test.add_input::<bool>(&[3], &[false, true, true]);
    test.add_output::<T>(&[2], &[of(1), of(2)]).run();
}

fn non_zero_case<T: Element>(opset: i64, of: fn(i64) -> T) {
    let mut test = OpTester::with_opset("NonZero", opset);
    test.add_input::<T>(&[2, 2], &[of(0), of(1), of(1), of(0)]);
    test.add_output::<i64>(&[2, 2], &[0, 1, 1, 0]).run();
}

fn top_k_case<T: Element>(opset: i64, of: fn(i64) -> T) {
    let mut test = OpTester::with_opset("TopK", opset);
    if opset < 10 {
        test.add_attribute_int("k", 2);
    }
    test.add_input::<T>(&[4], &[of(1), of(3), of(2), of(0)]);
    if opset >= 10 {
        test.add_input::<i64>(&[1], &[2]);
    }
    test.add_output::<T>(&[2], &[of(3), of(2)]).add_output::<i64>(&[2], &[1, 2]).run();
}

fn unique_case<T: Element>(opset: i64, of: fn(i64) -> T) {
    let mut test = OpTester::with_opset("Unique", opset);
    test.add_input::<T>(&[4], &[of(2), of(1), of(2), of(0)]);
    test.add_output::<T>(&[3], &[of(0), of(1), of(2)]);
    test.add_output::<i64>(&[3], &[3, 1, 0]).add_output::<i64>(&[4], &[2, 1, 2, 0]);
    test.add_output::<i64>(&[3], &[1, 1, 2]).run();
}

#[test]
fn every_kernel_of_the_family_runs_at_the_first_and_last_opset_of_its_range_for_each_type() {
    let mut cases = Sample::new(SWEEP_MIRI_STRIDE);
    for opset in opsets(&[(1, Some(10)), (11, Some(12)), (13, None)]) {
        every_type!(
            cases,
            gather_case,
            opset,
            bool,
            f32,
            f64,
            i8,
            u8,
            i16,
            u16,
            i32,
            u32,
            i64,
            u64
        );
    }
    for opset in opsets(&[(11, Some(12)), (13, None)]) {
        every_type!(
            cases,
            gather_elements_case,
            opset,
            bool,
            f32,
            f64,
            i8,
            u8,
            i16,
            u16,
            i32,
            u32,
            i64,
            u64
        );
    }
    for opset in opsets(&[(11, Some(11)), (12, Some(12)), (13, None)]) {
        every_type!(
            cases,
            gather_nd_case,
            opset,
            bool,
            f32,
            f64,
            i8,
            u8,
            i16,
            u16,
            i32,
            u32,
            i64,
            u64
        );
    }
    let scatter_ops = [
        ("Scatter", opsets(&[(9, Some(10))])),
        ("ScatterElements", opsets(&[(11, Some(12)), (13, Some(15)), (16, Some(17)), (18, None)])),
    ];
    for (op, op_opsets) in scatter_ops {
        for opset in op_opsets {
            if cases.next() {
                scatter_case::<bool>(op, opset, |v| v % 2 != 0);
            }
            macro_rules! typed {
                ($($t:ty),*) => {
                    $(if cases.next() {
                        scatter_case::<$t>(op, opset, |v| v as $t);
                    })*
                };
            }
            typed!(f32, f64, i8, u8, i16, u16, i32, u32, i64, u64);
        }
    }
    for opset in opsets(&[(11, Some(12)), (13, Some(15)), (16, Some(17)), (18, None)]) {
        every_type!(
            cases,
            scatter_nd_case,
            opset,
            bool,
            f32,
            f64,
            i8,
            u8,
            i16,
            u16,
            i32,
            u32,
            i64,
            u64
        );
    }
    for opset in opsets(&[(24, None)]) {
        every_type!(
            cases,
            tensor_scatter_case,
            opset,
            bool,
            f32,
            f64,
            i8,
            u8,
            i16,
            u16,
            i32,
            u32,
            i64,
            u64
        );
    }
    for opset in opsets(&[(9, Some(10)), (11, None)]) {
        every_type!(
            cases,
            compress_case,
            opset,
            bool,
            f32,
            f64,
            i8,
            u8,
            i16,
            u16,
            i32,
            u32,
            i64,
            u64
        );
    }
    for opset in opsets(&[(9, Some(12)), (13, None)]) {
        every_type!(cases, non_zero_case, opset, bool, f32, i32, i64, u8);
    }
    for opset in opsets(&[(1, Some(9)), (10, Some(10))]) {
        every_type!(cases, top_k_case, opset, f32, f64);
    }
    for opset in opsets(&[(11, Some(23)), (24, None)]) {
        every_type!(cases, top_k_case, opset, f32, f64, i64, i32, i8, i16, u8);
    }
    for opset in opsets(&[(11, None)]) {
        every_type!(cases, unique_case, opset, f32, f64, i8, i64);
    }
    // The runs of the sweep: one per kernel, opset and type.
    assert_eq!(cases.offered(), 504);
}

mod compress;
mod gather;
mod gather_elements;
mod gather_nd;
mod nonzero;
mod scatter;
mod scatter_nd;
mod split;
mod tensor_scatter;
mod topk;
mod unique;
