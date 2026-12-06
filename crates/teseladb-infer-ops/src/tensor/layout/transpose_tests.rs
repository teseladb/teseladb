// Origin: dfcc9236b1541de60d34d62b6f072e52497ac0c24bd75c78d0a3f8c9918ac4a2
//! The tests of the original for Transpose (026 T243, FR-117, FR-128), translated from its tests on the CPU
//! (`test/providers/cpu/tensor/transpose_test.cc`): those of 16-bit floats, of 2 and 4-bit integers, of strings and of
//! other providers stay out with their types and providers. The part of `DoTransposeEltWise` that checks the helper
//! writes nothing past its buffer has no counterpart: the kernel here writes through slices of the output's length.
//! The original's message of a permutation of another rank comes from the format's shape inference, which the tester
//! here does not run; the kernel refuses it with its own. After them, the original's large shapes of other providers
//! run here against the element-by-element definition, and one test runs every kernel of `import/runtime-ops.tsv`.

use teseladb_infer::tensor::{DataType, Element};

use super::transpose::is_transpose_reshape;
use crate::tests::miri_sample::{Sample, size};
use crate::tests::support::{LATEST_OPSET, OpTester, uniform};

/// The opsets of most of the original's tests.
const OPSETS_7_21: [i64; 2] = [7, 21];

/// The original's `TransposeTest`: Transpose of `x` of `dims` with `perm` when given, at each of `opsets`.
fn transpose<T: Element>(
    dims: &[usize],
    x: &[T],
    perm: Option<&[i64]>,
    out_dims: &[usize],
    expected: &[T],
    opsets: &[i64],
) {
    for &opset in opsets {
        let mut test = OpTester::with_opset("Transpose", opset);
        if let Some(perm) = perm {
            test.add_attribute_ints("perm", perm);
        }
        test.add_input::<T>(dims, x).add_output::<T>(out_dims, expected);
        test.run();
    }
}

/// `a.b` as the float literal the original writes.
fn v(a: u32, b: u32) -> f32 {
    format!("{a}.{b}").parse().expect("a float literal")
}

#[test]
fn is_transpose_reshape_test() {
    let dims = [1, 2, 3, 4, 1];
    assert!(is_transpose_reshape(&[0, 1, 2, 3, 4], &dims));
    assert!(is_transpose_reshape(&[1, 2, 3, 0, 4], &dims));
    assert!(is_transpose_reshape(&[4, 1, 0, 2, 3], &dims));
    assert!(!is_transpose_reshape(&[4, 1, 0, 3, 2], &dims));
}

#[test]
fn perm_rank_does_not_match_tensor_rank() {
    let mut test = OpTester::with_opset("Transpose", 7);
    test.add_attribute_ints("perm", &[0, 2, 1]);
    test.add_input::<f32>(&[1, 2, 3, 4], &[0.0; 24]).add_output::<f32>(&[1, 3, 2, 4], &[0.0; 24]);
    test.run_expect_failure("perm size: 3 does not match input rank: 4");
}

#[test]
fn two_dim_no_attr_and_two_dim() {
    let x = [1.0f32, 2.0, 3.0, 4.0, 5.0, 6.0];
    let y = [1.0f32, 4.0, 2.0, 5.0, 3.0, 6.0];
    transpose(&[2, 3], &x, None, &[3, 2], &y, &OPSETS_7_21);
    transpose(&[2, 3], &x, Some(&[1, 0]), &[3, 2], &y, &OPSETS_7_21);
}

#[test]
fn two_dim_of_double_int32_int16_and_int8() {
    let perm: Option<&[i64]> = Some(&[1, 0]);
    transpose(
        &[2, 3],
        &[1.0f64, 2.0, 3.0, 4.0, 5.0, 6.0],
        perm,
        &[3, 2],
        &[1.0, 4.0, 2.0, 5.0, 3.0, 6.0],
        &[7],
    );
    transpose(&[2, 3], &[1i32, 2, 3, 4, 5, 6], perm, &[3, 2], &[1, 4, 2, 5, 3, 6], &OPSETS_7_21);
    transpose(&[2, 3], &[1i16, 2, 3, 4, 5, 6], perm, &[3, 2], &[1, 4, 2, 5, 3, 6], &OPSETS_7_21);
    transpose(&[2, 3], &[1i8, 2, 3, 4, 5, 6], perm, &[3, 2], &[1, 4, 2, 5, 3, 6], &OPSETS_7_21);
}

/// The original's 4x2x3 input: block `b` holds `1.b` to `6.b`.
fn blocks() -> Vec<f32> {
    (0..4).flat_map(|b| (1..=6).map(move |a| v(a, b))).collect()
}

#[test]
fn transpose_021() {
    let y: Vec<f32> = (0..4).flat_map(|b| [1, 4, 2, 5, 3, 6].map(|a| v(a, b))).collect();
    transpose(&[4, 2, 3], &blocks(), Some(&[0, 2, 1]), &[4, 3, 2], &y, &OPSETS_7_21);
}

#[test]
fn transpose_120() {
    let y: Vec<f32> = (1..=6).flat_map(|a| (0..4).map(move |b| v(a, b))).collect();
    transpose(&[4, 2, 3], &blocks(), Some(&[1, 2, 0]), &[2, 3, 4], &y, &OPSETS_7_21);
}

#[test]
fn transpose_102() {
    let y: Vec<f32> = [[1, 2, 3], [4, 5, 6]]
        .iter()
        .flat_map(|row| (0..4).flat_map(move |b| row.map(|a| v(a, b))))
        .collect();
    transpose(&[4, 2, 3], &blocks(), Some(&[1, 0, 2]), &[2, 4, 3], &y, &OPSETS_7_21);
}

#[test]
fn transpose_reshape() {
    let x = blocks();
    transpose(&[1, 4, 2, 1, 3], &x, Some(&[1, 3, 2, 4, 0]), &[4, 1, 2, 3, 1], &x, &OPSETS_7_21);
}

#[test]
fn six_dim() {
    let x: Vec<f32> = (0..64).map(|i| i as f32).collect();
    let y: Vec<f32> = [0, 32, 16, 48].iter().flat_map(|&s| (s..s + 16).map(|i| i as f32)).collect();
    let dims = [2; 6];
    transpose(&dims, &x, Some(&[1, 0, 2, 3, 4, 5]), &dims, &y, &OPSETS_7_21);
}

macro_rules! nchw2nhwc {
    ($($t:ty),*) => {$(
        let x: Vec<$t> = (1..=12).collect();
        let y: Vec<$t> = vec![1, 5, 9, 2, 6, 10, 3, 7, 11, 4, 8, 12];
        transpose(&[1, 3, 2, 2], &x, Some(&[0, 2, 3, 1]), &[1, 2, 2, 3], &y, &[7]);
    )*};
}

#[test]
fn nchw2nhwc() {
    nchw2nhwc!(i8, i16, u32, u64);
}

macro_rules! nhwc2nchw {
    ($($t:ty),*) => {$(
        let x: Vec<$t> = (1..=16).collect();
        let y: Vec<$t> = vec![1, 3, 5, 7, 2, 4, 6, 8, 9, 11, 13, 15, 10, 12, 14, 16];
        transpose(&[2, 2, 2, 2], &x, Some(&[0, 3, 1, 2]), &[2, 2, 2, 2], &y, &[7]);
    )*};
}

#[test]
fn nhwc2nchw() {
    nhwc2nchw!(u8, i16, u32, i64);
}

#[test]
fn single_axis_moving_inwards_block_copy() {
    let x: Vec<u64> = (1..=16).collect();
    let y: Vec<u64> = vec![1, 2, 9, 10, 3, 4, 11, 12, 5, 6, 13, 14, 7, 8, 15, 16];
    transpose(&[2, 2, 2, 2], &x, Some(&[1, 2, 0, 3]), &[2, 2, 2, 2], &y, &[7]);
}

#[test]
fn n_dim_and_do_transpose_elt_wise() {
    let x: Vec<f32> = (1..=16).map(|i| i as f32).collect();
    let d = [2, 2, 2, 2];
    let y: Vec<f32> =
        [1, 2, 3, 4, 9, 10, 11, 12, 5, 6, 7, 8, 13, 14, 15, 16].map(|i| i as f32).to_vec();
    transpose(&d, &x, Some(&[1, 0, 2, 3]), &d, &y, &[7]);
    let y2: Vec<f32> =
        [1, 3, 2, 4, 9, 11, 10, 12, 5, 7, 6, 8, 13, 15, 14, 16].map(|i| i as f32).to_vec();
    transpose(&d, &x, Some(&[1, 0, 3, 2]), &d, &y2, &[7]);
}

#[test]
fn do_transpose_impl() {
    let x: Vec<f32> = (0..30).map(|i| i as f32).collect();
    let y: Vec<f32> = [
        0, 1, 2, 6, 7, 8, 12, 13, 14, 18, 19, 20, 24, 25, 26, 3, 4, 5, 9, 10, 11, 15, 16, 17, 21,
        22, 23, 27, 28, 29,
    ]
    .map(|i| i as f32)
    .to_vec();
    transpose(&[5, 2, 1, 3], &x, Some(&[2, 1, 0, 3]), &[1, 2, 5, 3], &y, &[7]);
}

/// The element-by-element definition of Transpose: output index `o` takes input index `sum(o[k] * stride[perm[k]])`.
fn reference(x: &[f32], dims: &[usize], perm: &[usize]) -> (Vec<usize>, Vec<f32>) {
    let rank = dims.len();
    let mut strides = vec![1; rank];
    for i in (0..rank.saturating_sub(1)).rev() {
        strides[i] = strides[i + 1] * dims[i + 1];
    }
    let out_dims: Vec<usize> = perm.iter().map(|&p| dims[p]).collect();
    let mut index = vec![0; rank];
    let mut y = Vec::with_capacity(x.len());
    for _ in 0..x.len() {
        y.push(x[(0..rank).map(|k| index[k] * strides[perm[k]]).sum::<usize>()]);
        for k in (0..rank).rev() {
            index[k] += 1;
            if index[k] < out_dims[k] {
                break;
            }
            index[k] = 0;
        }
    }
    (out_dims, y)
}

// The original runs these shapes on another provider against its CPU kernel (Transpose0213, Transpose0213_V2 and
// Transpose3DImpl); here the kernel runs against the definition with the original's shapes (under Miri the same
// permutations of an outer dimension of 1 and short inner ones).
#[test]
fn transpose_0213_and_3d_impl_shapes() {
    let (outer, d12, d16, d24, d64, d99, d128) = (
        size(64, 1),
        size(12, 3),
        size(16, 2),
        size(24, 3),
        size(64, 4),
        size(99, 5),
        size(128, 8),
    );
    let cases: [(Vec<usize>, &[usize]); 6] = [
        (vec![outer, d128, d16, d64], &[0, 2, 1, 3]),
        (vec![outer, d128, d64, 2], &[0, 2, 1, 3]),
        (vec![outer, d128, d16, d64], &[0, 2, 3, 1]),
        (vec![outer, d16, d64, d128], &[0, 3, 1, 2]),
        (vec![outer, d12, d128], &[0, 2, 1]),
        (vec![outer, d99, d24], &[0, 2, 1]),
    ];
    for (i, (dims, perm)) in cases.into_iter().enumerate() {
        let dims = dims.as_slice();
        let x = uniform(i as u64 + 1, dims.iter().product(), -10.0, 10.0);
        let (out_dims, y) = reference(&x, dims, perm);
        let perm: Vec<i64> = perm.iter().map(|&p| p as i64).collect();
        // The input and the expected output, or the output and the kernel's work, in the memory of the job.
        let bytes = 2 * size_of_val(x.as_slice());
        let mut test = OpTester::new("Transpose");
        test.set_job_memory(bytes).add_attribute_ints("perm", &perm);
        test.add_input::<f32>(dims, &x).add_output::<f32>(&out_dims, &y);
        test.run();
    }
}

// Every kernel of Transpose in import/runtime-ops.tsv, each version range at its first and last opset (7 at least,
// the first the executor loads) and each element type of contracts/graph-runtime.md.

const RANGES: &[(i64, Option<i64>)] =
    &[(1, Some(12)), (13, Some(20)), (21, Some(22)), (23, Some(23)), (24, Some(24)), (25, None)];

fn small<T: Element + TryFrom<u8>>() -> Vec<T> {
    (0..6u8).map(|v| T::try_from(v).ok().expect("a small value fits every numeric type")).collect()
}

fn sweep<T: Element>(opset: i64, x: &[T]) {
    let y = [x[0], x[3], x[1], x[4], x[2], x[5]];
    transpose(&[2, 3], x, Some(&[1, 0]), &[3, 2], &y, &[opset]);
}

/// Under Miri, every this many kernels of the sweep run.
const SWEEP_MIRI_STRIDE: usize = 23;

#[test]
fn every_kernel_runs_at_the_first_and_last_opset_of_its_range_for_each_type() {
    let mut cases = Sample::new(SWEEP_MIRI_STRIDE);
    for &(since, until) in RANGES {
        for opset in [since.max(7), until.unwrap_or(LATEST_OPSET)] {
            for dtype in DataType::ALL.into_iter().filter(|_| cases.next()) {
                match dtype {
                    DataType::F32 => sweep::<f32>(opset, &small::<f32>()),
                    DataType::F64 => sweep::<f64>(opset, &small::<f64>()),
                    DataType::I8 => sweep::<i8>(opset, &small::<i8>()),
                    DataType::I16 => sweep::<i16>(opset, &small::<i16>()),
                    DataType::I32 => sweep::<i32>(opset, &small::<i32>()),
                    DataType::I64 => sweep::<i64>(opset, &small::<i64>()),
                    DataType::U8 => sweep::<u8>(opset, &small::<u8>()),
                    DataType::U16 => sweep::<u16>(opset, &small::<u16>()),
                    DataType::U32 => sweep::<u32>(opset, &small::<u32>()),
                    DataType::U64 => sweep::<u64>(opset, &small::<u64>()),
                    DataType::Bool => {
                        sweep::<bool>(opset, &[true, false, true, false, false, true])
                    }
                }
            }
        }
    }
    assert_eq!(cases.offered(), RANGES.len() * 2 * DataType::ALL.len());
}
