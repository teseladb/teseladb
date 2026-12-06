// Origin: 772919f559950f4920bd5f8788c34065b600845d36f6eafd59f78a1aaea892f9
//! The tests of the original for Slice (026 T243, FR-117, FR-128), translated from its tests on the CPU
//! (`test/providers/cpu/tensor/slice_op.test.cc`). `run_slice` is the original's `RunSliceTest`: the case at opset 9
//! with attributes (unless it is for opset 10 only), then at opset 10 with the bounds as inputs and as weights of the
//! graph. The tests of strings and of 16-bit floats stay out with their types. After them, one test runs every kernel
//! of `import/runtime-ops.tsv` of the operator at the first and last opset of its range, for each element type and
//! both types of the bounds.

use teseladb_infer::tensor::Element;

use crate::tests::miri_sample::Sample;
use crate::tests::support::{LATEST_OPSET, OpTester};

/// The starts, ends, axes and steps of a case; empty axes or steps are left out.
type Bounds<'a> = (&'a [i64], &'a [i64], &'a [i64], &'a [i64]);

/// The case at opset 9, with the bounds as attributes.
fn run_v9<T: Element>(
    dims: &[usize],
    input: &[T],
    bounds: Bounds<'_>,
    out: &[usize],
    output: &[T],
) {
    let (starts, ends, axes, _) = bounds;
    let mut test = OpTester::with_opset("Slice", 9);
    test.add_attribute_ints("starts", starts).add_attribute_ints("ends", ends);
    if !axes.is_empty() {
        test.add_attribute_ints("axes", axes);
    }
    test.add_input::<T>(dims, input).add_output::<T>(out, output).run();
}

/// The case at `opset` (10 or later), with the bounds of type `B` as inputs or as weights of the graph.
fn run_dynamic<T: Element, B: Element + TryFrom<i64>>(
    opset: i64,
    dims: &[usize],
    input: &[T],
    bounds: Bounds<'_>,
    out: &[usize],
    output: &[T],
) {
    let (starts, ends, axes, steps) = bounds;
    let typed = |v: &[i64]| -> Vec<B> {
        v.iter().map(|&x| B::try_from(x).ok().expect("bound of the test's type")).collect()
    };
    for initializer in [false, true] {
        let mut test = OpTester::with_opset("Slice", opset);
        test.add_input::<T>(dims, input);
        for values in [starts, ends] {
            test.add_input_initializer::<B>(&[values.len()], &typed(values), initializer);
        }
        for values in [axes, steps] {
            if !values.is_empty() {
                test.add_input_initializer::<B>(&[values.len()], &typed(values), initializer);
            }
        }
        test.add_output::<T>(out, output).run();
    }
}

/// The original's `RunSliceTest` for opsets 9 and 10.
fn run_slice<T: Element>(dims: &[usize], input: &[T], bounds: Bounds<'_>, out: &[usize], y: &[T]) {
    run_v9(dims, input, bounds, out, y);
    run_slice10(dims, input, bounds, out, y);
}

/// The original's `RunSliceTest` with `v10_only`.
fn run_slice10<T: Element>(
    dims: &[usize],
    input: &[T],
    bounds: Bounds<'_>,
    out: &[usize],
    y: &[T],
) {
    run_dynamic::<T, i64>(10, dims, input, bounds, out, y);
}

const SIX: [f32; 6] = [0.0, 1.0, 2.0, 3.0, 4.0, 5.0];
const FOUR: [f32; 4] = [1.0, 2.0, 3.0, 4.0];
const EIGHT: [f32; 8] = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0];
const I32_MAX: i64 = i32::MAX as i64;
const I32_MIN: i64 = i32::MIN as i64;
const MAX: i64 = i64::MAX;
const MIN: i64 = i64::MIN;

#[rustfmt::skip]
const SIX_BY_FOUR: [f32; 24] = [
    0.0, 1.0, 2.0, 3.0,
    10.0, 11.0, 12.0, 13.0,
    20.0, 21.0, 22.0, 23.0,
    30.0, 31.0, 32.0, 33.0,
    40.0, 41.0, 42.0, 43.0,
    50.0, 51.0, 52.0, 53.0,
];

#[rustfmt::skip]
const CUBE: [f32; 27] = [
    111.0, 112.0, 113.0, 121.0, 122.0, 123.0, 131.0, 132.0, 133.0,
    211.0, 212.0, 213.0, 221.0, 222.0, 223.0, 231.0, 232.0, 233.0,
    311.0, 312.0, 313.0, 321.0, 322.0, 323.0, 331.0, 332.0, 333.0,
];

#[rustfmt::skip]
const CUBE_I32: [i32; 27] = [
    27, 20, 2, 4, 26, 11, 26, 5, 17,
    0, 21, 6, 22, 13, 29, 19, 17, 27,
    4, 20, 12, 3, 9, 24, 17, 6, 24,
];

#[rustfmt::skip]
const SIXTEEN: [f32; 16] = [
    1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0,
    -1.0, -2.0, -3.0, -4.0, -5.0, -6.0, -7.0, -8.0,
];

#[test]
fn slice_1d() {
    run_slice::<f32>(&[6], &SIX, (&[3], &[2], &[0], &[]), &[0], &[]);
    run_slice::<f32>(&[6], &SIX, (&[2], &[2], &[0], &[]), &[0], &[]);
    run_slice::<f32>(&[6], &SIX, (&[2], &[4], &[0], &[]), &[2], &[2.0, 3.0]);
    run_slice::<f32>(&[1000], &[2.0; 1000], (&[2], &[502], &[0], &[]), &[500], &[2.0; 500]);
    let x = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0];
    run_slice::<f32>(&[6], &x, (&[0], &[10], &[], &[]), &[6], &x);
    run_slice::<f32>(&[6], &x, (&[1000], &[1001], &[], &[]), &[0], &[]);
}

#[test]
fn slice_2d_and_3d() {
    let x = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0];
    run_slice::<f32>(&[2, 3], &x, (&[0, 1000], &[10, 1000], &[0, 1], &[]), &[2, 0], &[]);
    let y = [10.0, 11.0, 12.0, 13.0, 20.0, 21.0, 22.0, 23.0];
    run_slice::<f32>(&[6, 4], &SIX_BY_FOUR, (&[1], &[3], &[0], &[]), &[2, 4], &y);
    let y = [32.0, 33.0, 42.0, 43.0];
    run_slice::<f32>(&[6, 4], &SIX_BY_FOUR, (&[2, 3], &[1000, -1], &[1, 0], &[]), &[2, 2], &y);
    run_slice::<f32>(&[6, 4], &SIX_BY_FOUR, (&[2, 3], &[1000, 3], &[1, 0], &[]), &[0, 2], &[]);
    run_slice::<f32>(&[2, 2], &FOUR, (&[0], &[1], &[], &[]), &[1, 2], &[1.0, 2.0]);
    let y = [122.0, 123.0, 132.0, 133.0, 222.0, 223.0, 232.0, 233.0, 322.0, 323.0, 332.0, 333.0];
    run_slice::<f32>(&[3, 3, 3], &CUBE, (&[0, 1, 1], &[1000; 3], &[], &[]), &[3, 2, 2], &y);
}

/// The original's `TestSlice1DIntData` (its 16-bit float case stays out).
fn slice_1d_int_data<T: Element>(x: &[T], y: &[T]) {
    run_slice::<T>(&[6], x, (&[2], &[4], &[0], &[]), &[2], y);
}

#[test]
fn slice_1d_int32_int64_and_float() {
    slice_1d_int_data::<i32>(&[0, 1, 2, 3, 4, 5], &[2, 3]);
    slice_1d_int_data::<i64>(&[0, 1, 2, 3, 4, 5], &[2, 3]);
    slice_1d_int_data::<f32>(&SIX, &[2.0, 3.0]);
}

#[test]
fn slice_1d_with_steps() {
    run_slice10::<f32>(&[6], &SIX, (&[0], &[6], &[0], &[2]), &[3], &[0.0, 2.0, 4.0]);
    run_slice10::<f32>(&[4], &FOUR, (&[-1], &[-4], &[0], &[-1]), &[3], &[4.0, 3.0, 2.0]);
    run_slice10::<f32>(&[6], &SIX, (&[0], &[6], &[0], &[-1]), &[0], &[]);
    run_slice10::<f32>(&[6], &SIX, (&[0], &[-10], &[0], &[-1]), &[1], &[0.0]);
    let y = [5.0, 4.0, 3.0, 2.0, 1.0];
    run_slice10::<f32>(&[6], &SIX, (&[5], &[0], &[0], &[-1]), &[5], &y);
    run_slice10::<f32>(&[6], &SIX, (&[7], &[0], &[0], &[-3]), &[2], &[5.0, 2.0]);
}

#[test]
fn slice_2d_with_steps() {
    run_slice10::<f32>(&[2, 4], &EIGHT, (&[1, 0], &[2, 3], &[0, 1], &[1, 2]), &[1, 2], &[5.0, 7.0]);
    let y = [2.0, 3.0, 4.0];
    run_slice10::<f32>(&[2, 4], &EIGHT, (&[0, 1], &[-1, 1000], &[], &[]), &[1, 3], &y);
    run_slice10::<f32>(&[2, 4], &EIGHT, (&[1, 0], &[2, 3], &[0, 1], &[-1, -2]), &[0, 0], &[]);
    run_slice10::<f32>(&[2, 4], &EIGHT, (&[1, 3], &[0, 1], &[0, 1], &[-1, -2]), &[1, 1], &[8.0]);
}

#[test]
fn slice_3d_with_steps() {
    let all = (&[0, 1, 1][..], &[1000, 1000, 1000][..], &[0, 1, 2][..], &[2, 2, 2][..]);
    run_slice10::<i32>(&[3, 3, 3], &CUBE_I32, all, &[2, 1, 1], &[26, 9]);
    let flatten = (&[0, 0, 1][..], &[1000, 1000, 1000][..], &[2, 1, 0][..], &[1, 1, 2][..]);
    let y = [0, 21, 6, 22, 13, 29, 19, 17, 27];
    run_slice10::<i32>(&[3, 3, 3], &CUBE_I32, flatten, &[1, 3, 3], &y);
    let subset = (&[1, 4][..], &[1000, 1][..], &[1, 2][..], &[3, -2][..]);
    run_slice10::<i32>(&[3, 3, 3], &CUBE_I32, subset, &[3, 1, 1], &[11, 29, 24]);
    let subset = (&[1, 4][..], &[1000, 2][..], &[1, 2][..], &[3, -2][..]);
    run_slice10::<i32>(&[3, 3, 3], &CUBE_I32, subset, &[3, 1, 0], &[]);
}

#[test]
fn slice_reverse() {
    let y = [4.0, 3.0, 2.0, 1.0];
    run_slice10::<f32>(&[4], &FOUR, (&[-1], &[I32_MAX], &[0], &[-1]), &[4], &y);
    run_slice10::<f32>(&[4], &FOUR, (&[-1], &[I32_MIN], &[0], &[-1]), &[4], &y);
    run_slice10::<f32>(&[4], &FOUR, (&[-1], &[-5], &[0], &[-1]), &[4], &y);
    let all = (&[-1, -1][..], &[MIN, MIN][..], &[0, 1][..], &[-1, -1][..]);
    run_slice10::<f32>(&[2, 2], &FOUR, all, &[2, 2], &y);
    let y = [2.0, 1.0, 4.0, 3.0];
    run_slice10::<f32>(&[2, 2], &FOUR, (&[-1], &[MIN], &[1], &[-1]), &[2, 2], &y);
    run_slice10::<f32>(&[2, 2], &FOUR, (&[-1], &[MIN], &[-1], &[-1]), &[2, 2], &y);
    let y = [3.0, 4.0, 1.0, 2.0];
    run_slice10::<f32>(&[2, 2], &FOUR, (&[-1], &[MIN], &[0], &[-1]), &[2, 2], &y);
    run_slice10::<f32>(&[2, 2], &FOUR, (&[0], &[MAX], &[1], &[1]), &[2, 2], &FOUR);
}

#[test]
fn slice_optional_axes_input_alone_missing() {
    let mut test = OpTester::with_opset("Slice", 10);
    test.add_input::<f32>(&[6], &SIX).add_input::<i64>(&[1], &[2]).add_input::<i64>(&[1], &[4]);
    test.add_optional_input_edge::<i64>().add_input::<i64>(&[1], &[1]);
    test.add_output::<f32>(&[2], &[2.0, 3.0]).run();
}

/// Slice at opset 10 of a 2 by 2 tensor with `starts`, `ends` and `axes`, which fails with `message`.
fn fails(starts: &[i64], ends: &[i64], axes: &[i64], message: &str) {
    let mut test = OpTester::with_opset("Slice", 10);
    test.add_input::<f32>(&[2, 2], &FOUR).add_input::<i64>(&[starts.len()], starts);
    test.add_input::<i64>(&[ends.len()], ends).add_input::<i64>(&[axes.len()], axes);
    test.add_output::<f32>(&[1, 2], &[1.0, 2.0]).run_expect_failure(message);
}

#[test]
fn slice_invalid_axes() {
    fails(&[0], &[1], &[2], "axis outside of the tensor dimension count");
    fails(&[0, 0], &[1, 1], &[0, 0], "'axes' has duplicates");
}

#[test]
fn slice_5d() {
    let bounds = (&[0, 1, 1, 0][..], &[1, 2, MAX, 6][..], &[0, 1, 2, 3][..], &[][..]);
    let y = [-5.0, -6.0, -7.0, -8.0];
    run_slice10::<f32>(&[1, 2, 2, 2, 2], &SIXTEEN, bounds, &[1, 1, 1, 2, 2], &y);
    let large_step = (&[0][..], &[1][..], &[1][..], &[MAX][..]);
    run_slice10::<f32>(&[1, 2, 2, 2, 2], &SIXTEEN, large_step, &[1, 1, 2, 2, 2], &SIXTEEN[..8]);
    let x: Vec<f32> = SIXTEEN.repeat(3);
    let y = [5.0, 6.0, 7.0, 8.0, -1.0, -2.0, -3.0, -4.0];
    let y: Vec<f32> = y.repeat(2);
    run_slice10::<f32>(
        &[1, 3, 4, 2, 2],
        &x,
        (&[0, 1], &[2, 3], &[1, 2], &[]),
        &[1, 2, 2, 2, 2],
        &y,
    );
}

#[test]
fn slice_empty_dim() {
    run_slice::<f32>(&[0, 6], &[], (&[0], &[1], &[0], &[]), &[0, 6], &[]);
    run_slice::<f32>(&[0, 6], &[], (&[1], &[0], &[0], &[-1]), &[0, 6], &[]);
}

#[test]
fn slice_coalesce_dims() {
    let dims = [1, 2, 2, 2, 2];
    let y = [-5.0, -6.0, -7.0, -8.0];
    run_slice10::<f32>(
        &[2, 2, 2, 2],
        &SIXTEEN,
        (&[1, 1], &[0, 2], &[0, 1], &[-1, 1]),
        &[1, 1, 2, 2],
        &y,
    );
    let y = [5.0, 6.0, 7.0, 8.0, -5.0, -6.0, -7.0, -8.0];
    run_slice10::<f32>(&dims, &SIXTEEN, (&[1], &[MAX], &[2], &[]), &[1, 2, 1, 2, 2], &y);
    let y = [-3.0, -4.0, -7.0, -8.0];
    run_slice10::<f32>(&dims, &SIXTEEN, (&[1, 1], &[MAX, MAX], &[1, 3], &[]), &[1, 1, 2, 1, 2], &y);
    run_slice10::<f32>(&[1, 1, 1], &[1.0], (&[0], &[MAX], &[1], &[]), &[1, 1, 1], &[1.0]);
}

#[test]
fn slice_of_a_scalar_is_refused() {
    let mut test = OpTester::with_opset("Slice", 13);
    test.add_input::<f32>(&[], &[1.0]).add_input::<i64>(&[1], &[0]).add_input::<i64>(&[1], &[1]);
    test.add_output::<f32>(&[1], &[1.0]).run_expect_failure("Cannot slice scalars");
}

#[test]
fn every_index_a_plan_reads_is_checked_against_its_axis() {
    use super::slice::{Plan, check_indices};
    let plan = |starts: Vec<i64>, steps: Vec<i64>, out: Vec<usize>| Plan { starts, steps, out };
    assert!(check_indices(&[4, 3], &plan(vec![0, 2], vec![1, -1], vec![4, 3])).is_ok());
    assert!(check_indices(&[4, 3], &plan(vec![4, 0], vec![1, 1], vec![0, 3])).is_ok());
    let past_the_end = check_indices(&[4, 3], &plan(vec![1, 0], vec![1, 1], vec![4, 3]));
    assert!(past_the_end.is_err_and(|e| e.to_string().contains("index 4 of axis 0")));
    let before_the_start = check_indices(&[4, 3], &plan(vec![0, 1], vec![1, -1], vec![4, 3]));
    assert!(before_the_start.is_err_and(|e| e.to_string().contains("index -1 of axis 1")));
}

// Every kernel of the operator in import/runtime-ops.tsv (1 to 9, 10, 11 to 12 and from 13) at its first and last
// opset (7 at least, the first the executor loads), for each element type of its registration and both types of the
// bounds (strings stay out).

fn sweep<T: Element>(x: [T; 6], cases: &mut Sample) {
    let y = [x[4], x[2]];
    let bounds = (&[1, -2][..], &[0, 0][..], &[0, 1][..], &[-1, -2][..]);
    if cases.next() {
        run_v9::<T>(&[2, 3], &x, (&[1, 0], &[2, 3], &[0, 1], &[]), &[1, 3], &x[3..]);
    }
    for opset in [10, 11, 12, 13, LATEST_OPSET] {
        if cases.next() {
            run_dynamic::<T, i64>(opset, &[2, 3], &x, bounds, &[1, 1], &y[..1]);
        }
        if cases.next() {
            run_dynamic::<T, i32>(opset, &[2, 3], &x, bounds, &[1, 1], &y[..1]);
        }
    }
}

/// Under Miri, every this many kernels of the sweep run.
const SWEEP_MIRI_STRIDE: usize = 23;

#[test]
fn every_kernel_runs_at_the_first_and_last_opset_of_its_range_for_each_type() {
    for opset in [7, 9] {
        let mut test = OpTester::with_opset("Slice", opset);
        test.add_attribute_ints("starts", &[1]).add_attribute_ints("ends", &[3]);
        test.add_input::<f32>(&[4], &FOUR).add_output::<f32>(&[2], &[2.0, 3.0]).run();
    }
    let mut cases = Sample::new(SWEEP_MIRI_STRIDE);
    sweep::<f32>([0.0, 1.0, 2.0, 3.0, 4.0, 5.0], &mut cases);
    sweep::<f64>([0.0, 1.0, 2.0, 3.0, 4.0, 5.0], &mut cases);
    sweep::<i8>([0, 1, 2, 3, 4, 5], &mut cases);
    sweep::<i16>([0, 1, 2, 3, 4, 5], &mut cases);
    sweep::<i32>([0, 1, 2, 3, 4, 5], &mut cases);
    sweep::<i64>([0, 1, 2, 3, 4, 5], &mut cases);
    sweep::<u8>([0, 1, 2, 3, 4, 5], &mut cases);
    sweep::<u16>([0, 1, 2, 3, 4, 5], &mut cases);
    sweep::<u32>([0, 1, 2, 3, 4, 5], &mut cases);
    sweep::<u64>([0, 1, 2, 3, 4, 5], &mut cases);
    sweep::<bool>([true, false, false, true, true, false], &mut cases);
    assert_eq!(cases.offered(), 11 * 11);
}
