// Origin: fe1c940d253000b5643cec5615fdca9084c3dee0483feb165356d048ce190637
//! The tests of the original for EyeLike (026 T243, FR-117, FR-128), translated from its tests on the CPU
//! (`test/providers/cpu/tensor/eyelike_op_test.cc`), all of them. After them, one test runs every kernel of
//! `import/runtime-ops.tsv` of the operator, each version range at its first and last opset and each pair of element
//! types.

use teseladb_infer::tensor::Element;

use crate::math::binary::num::Num;
use crate::tests::miri_sample::sample;
use crate::tests::support::{LATEST_OPSET, OpTester};

/// The format's code of int64 and of float, as the original's tests write them in `dtype`.
const INT64: i64 = 7;
const FLOAT: i64 = 1;

/// EyeLike at opset 9 of an input of `dims` filled with zeros of `I`, with `k` and `dtype` when given.
fn eye_like<I: Element, O: Element>(
    dims: &[usize],
    k: Option<i64>,
    dtype: Option<i64>,
    expected: &[O],
) {
    let mut test = OpTester::with_opset("EyeLike", 9);
    test.add_input::<I>(dims, &vec![I::default(); dims.iter().product()]);
    if let Some(k) = k {
        test.add_attribute_int("k", k);
    }
    if let Some(dtype) = dtype {
        test.add_attribute_int("dtype", dtype);
    }
    test.add_output::<O>(dims, expected);
    test.run();
}

#[test]
fn eye_like_default() {
    eye_like::<f32, f32>(&[3, 2], None, None, &[1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
}

#[test]
fn eye_like_different_dtype() {
    eye_like::<f32, i64>(&[3, 3], None, Some(INT64), &[1, 0, 0, 0, 1, 0, 0, 0, 1]);
}

#[test]
fn eye_like_k_edge_case_1() {
    eye_like::<i64, i64>(&[3, 2], Some(3), Some(INT64), &[0; 6]);
}

#[test]
fn eye_like_k_edge_case_2() {
    eye_like::<i64, i64>(&[3, 2], Some(-3), None, &[0; 6]);
}

#[test]
fn eye_like_upper_diagonal() {
    let y = [0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0];
    eye_like::<f32, f32>(&[3, 4], Some(2), None, &y);
}

#[test]
fn eye_like_upper_diagonal_2() {
    eye_like::<f32, f32>(&[3, 2], Some(1), None, &[0.0, 1.0, 0.0, 0.0, 0.0, 0.0]);
}

#[test]
fn eye_like_lower_diagonal() {
    eye_like::<f32, f32>(&[3, 2], Some(-1), Some(FLOAT), &[0.0, 0.0, 1.0, 0.0, 0.0, 1.0]);
}

#[test]
fn eye_like_lower_diagonal_2() {
    let y = [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0];
    eye_like::<f32, f32>(&[3, 4], Some(-2), Some(FLOAT), &y);
}

// Not in the original's kernel tests: the check of the rank, through the kernel.
#[test]
fn eye_like_refuses_an_input_that_is_not_a_matrix() {
    let mut test = OpTester::with_opset("EyeLike", 9);
    test.add_input::<f32>(&[2, 2, 2], &[0.0; 8]).add_output::<f32>(&[2, 2, 2], &[0.0; 8]);
    test.run_expect_failure("EyeLike : Input tensor dimension is not 2");
}

// Every kernel of the operator in import/runtime-ops.tsv, each version range at its first and last opset and each
// pair of the element types the original enables (float, double, uint64, int64, int32).

const RANGES: &[(i64, Option<i64>)] = &[(9, Some(21)), (22, None)];

/// The identity of 2 x 3 with `dtype` set to `O`'s type, from an input of type `I`, at `opset`.
fn sweep_pair<I: Element, O: Num>(opset: i64) {
    let one = O::from_f64(1.0);
    let zero = O::default();
    let mut test = OpTester::with_opset("EyeLike", opset);
    test.add_input::<I>(&[2, 3], &[I::default(); 6]);
    test.add_attribute_int("dtype", i64::from(O::DATA_TYPE.format_code()));
    test.add_output::<O>(&[2, 3], &[one, zero, zero, zero, one, zero]);
    test.run();
}

fn sweep_input<I: Element>(opset: i64) {
    sweep_pair::<I, f32>(opset);
    sweep_pair::<I, f64>(opset);
    sweep_pair::<I, u64>(opset);
    sweep_pair::<I, i64>(opset);
    sweep_pair::<I, i32>(opset);
}

#[test]
fn every_kernel_runs_at_the_first_and_last_opset_of_its_range_for_each_type() {
    // Under Miri, the kernels of every third opset run.
    let opsets = RANGES.iter().flat_map(|&(since, until)| [since, until.unwrap_or(LATEST_OPSET)]);
    for opset in sample(opsets, 3) {
        sweep_input::<f32>(opset);
        sweep_input::<f64>(opset);
        sweep_input::<u64>(opset);
        sweep_input::<i64>(opset);
        sweep_input::<i32>(opset);
    }
    // A type the original does not enable has no kernel.
    let mut test = OpTester::with_opset("EyeLike", 22);
    test.add_input::<i8>(&[1, 1], &[0]).add_output::<i8>(&[1, 1], &[1]);
    test.run_expect_failure("no kernel of ai.onnx EyeLike version 22");
}
