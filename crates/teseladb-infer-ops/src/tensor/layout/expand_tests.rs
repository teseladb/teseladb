// Origin: e214e1bf20bc015fbbef57f8e10c4a10977213475ac7ccdad392e34034d91ff4
//! The tests of the original for Expand (026 T243, FR-117, FR-128), translated from its tests on the CPU
//! (`test/providers/cpu/tensor/expand_test.cc`): those of 16-bit floats stay out with their type, and those of strided
//! tensors with their provider (CUDA); the ones it runs on WebGPU repeat CPU cases already here. The original writes
//! each expected output out; here the cases whose outputs it writes in full keep them as literals, and the others take
//! them from the definition (each output element is the input element its index broadcasts to), which those literals
//! check. After them, one test runs every kernel of `import/runtime-ops.tsv` of the operator for each element type.

use teseladb_infer::tensor::Element;

use crate::tests::miri_sample::sample;
use crate::tests::support::{LATEST_OPSET, OpTester};

/// The output shape of Expand of `dims` to `shape`, and the input index of each output element.
fn broadcast(dims: &[usize], shape: &[usize]) -> (Vec<usize>, Vec<usize>) {
    let rank = dims.len().max(shape.len());
    let pad = |d: &[usize]| [vec![1; rank - d.len()], d.to_vec()].concat();
    let (x, s) = (pad(dims), pad(shape));
    let out: Vec<usize> = x.iter().zip(&s).map(|(&a, &b)| if a == 1 { b } else { a }).collect();
    let mut indices = Vec::new();
    let mut index = vec![0; rank];
    for _ in 0..out.iter().product::<usize>() {
        let mut flat = 0;
        for k in 0..rank {
            flat = flat * x[k] + if x[k] == 1 { 0 } else { index[k] };
        }
        indices.push(flat);
        for k in (0..rank).rev() {
            index[k] += 1;
            if index[k] < out[k] {
                break;
            }
            index[k] = 0;
        }
    }
    (out, indices)
}

/// Expand at `opset` of `x` of `dims` to `shape`, against `expected` of `out_dims`.
fn expand_at<T: Element>(
    opset: i64,
    dims: &[usize],
    x: &[T],
    shape: &[i64],
    out_dims: &[usize],
    expected: &[T],
) {
    let mut test = OpTester::with_opset("Expand", opset);
    test.add_input::<T>(dims, x).add_input::<i64>(&[shape.len()], shape);
    test.add_output::<T>(out_dims, expected).run();
}

/// Expand at opset 8 against the definition.
fn expand<T: Element>(dims: &[usize], x: &[T], shape: &[i64]) {
    let shape_dims: Vec<usize> = shape.iter().map(|&d| d as usize).collect();
    let (out, indices) = broadcast(dims, &shape_dims);
    let expected: Vec<T> = indices.iter().map(|&i| x[i]).collect();
    expand_at(8, dims, x, shape, &out, &expected);
}

#[test]
fn the_definition_gives_the_outputs_the_original_writes() {
    let pick = |dims: &[usize], x: &[i64], shape: &[usize]| -> Vec<i64> {
        broadcast(dims, shape).1.iter().map(|&i| x[i]).collect()
    };
    let row = [1, 2, 3, 1, 2, 3, 1, 2, 3, 4, 5, 6, 4, 5, 6, 4, 5, 6, 7, 8, 9, 7, 8, 9, 7, 8, 9];
    assert_eq!(pick(&[1, 3, 1, 3], &[1, 2, 3, 4, 5, 6, 7, 8, 9], &[3, 1, 3, 1]), row.repeat(3));
    let x = [1, 2, 3, 4, 5, 6, 7, 8];
    let y = [
        1, 1, 2, 2, 1, 1, 2, 2, 3, 3, 4, 4, 3, 3, 4, 4, 5, 5, 6, 6, 5, 5, 6, 6, 7, 7, 8, 8, 7, 7,
        8, 8,
    ];
    assert_eq!(pick(&[2, 2, 1, 2, 1], &x, &[1, 2, 2, 2, 2]), y);
    let y: Vec<i64> = (1..=6).flat_map(|v| [v; 8]).collect();
    assert_eq!(pick(&[3, 2, 1], &x[..6], &[3, 1, 8]), y);
    assert_eq!(broadcast(&[3, 2, 1], &[3, 1, 8]).0, [3, 2, 8]);
}

#[test]
fn expand_3x3_3x1_and_1x3_of_float_int32_and_int64() {
    expand::<f32>(&[1], &[1.0], &[3, 3]);
    expand::<f32>(&[3], &[1.0, 2.0, 3.0], &[3, 1]);
    expand::<f32>(&[3, 1], &[1.0, 2.0, 3.0], &[1, 3]);
    expand::<i32>(&[1], &[1], &[3, 3]);
    expand::<i32>(&[3], &[1, 2, 3], &[3, 1]);
    expand::<i32>(&[3, 1], &[1, 2, 3], &[1, 3]);
    expand::<i64>(&[1], &[1], &[3, 3]);
    expand::<i64>(&[3], &[1, 2, 3], &[3, 1]);
    expand::<i64>(&[3, 1], &[1, 2, 3], &[1, 3]);
}

#[test]
fn expand_3x1x3x1_int64() {
    let row = [1i64, 2, 3, 1, 2, 3, 1, 2, 3, 4, 5, 6, 4, 5, 6, 4, 5, 6, 7, 8, 9, 7, 8, 9, 7, 8, 9];
    let x = [1i64, 2, 3, 4, 5, 6, 7, 8, 9];
    expand_at(8, &[1, 3, 1, 3], &x, &[3, 1, 3, 1], &[3, 3, 3, 3], &row.repeat(3));
}

#[test]
fn expand_2x2x1x2x1_and_3x1x8_float() {
    let x: Vec<f32> = (1..=8).map(|v| v as f32).collect();
    let y: Vec<f32> = [
        1, 1, 2, 2, 1, 1, 2, 2, 3, 3, 4, 4, 3, 3, 4, 4, 5, 5, 6, 6, 5, 5, 6, 6, 7, 7, 8, 8, 7, 7,
        8, 8,
    ]
    .iter()
    .map(|&v| v as f32)
    .collect();
    expand_at(8, &[2, 2, 1, 2, 1], &x, &[1, 2, 2, 2, 2], &[2, 2, 2, 2, 2], &y);
    let y: Vec<f32> = (1..=6).flat_map(|v| [v as f32; 8]).collect();
    expand_at(8, &[3, 2, 1], &x[..6], &[3, 1, 8], &[3, 2, 8], &y);
}

#[test]
fn expand_of_bool() {
    expand::<bool>(&[1], &[true], &[3, 3]);
    expand::<bool>(&[3], &[false, true, false], &[3, 1]);
    expand::<bool>(&[3, 1], &[false, true, false], &[1, 3]);
    expand::<bool>(&[3, 1], &[false, true, false], &[1, 4]);
    expand::<bool>(&[1, 4], &[false, true, false, false], &[4, 1]);
}

#[test]
fn expand_of_uint8() {
    expand::<u8>(&[1], &[5], &[3, 3]);
    expand::<u8>(&[3], &[11, 22, 33], &[3, 1]);
    expand::<u8>(&[3, 1], &[11, 22, 33], &[1, 3]);
    expand::<u8>(&[3, 1], &[11, 22, 33], &[1, 4]);
    expand::<u8>(&[1, 4], &[10, 20, 30, 40], &[4, 1]);
}

#[test]
fn expand_scalar_float_and_int32() {
    expand_at::<f32>(8, &[], &[3.0], &[], &[], &[3.0]);
    expand_at::<i32>(8, &[], &[9], &[2, 3, 4], &[2, 3, 4], &[9; 24]);
}

// Not in the original's kernel tests: its check of the shapes, through the kernel.
#[test]
fn expand_refuses_shapes_that_do_not_broadcast() {
    let mut test = OpTester::with_opset("Expand", 13);
    test.add_input::<f32>(&[2], &[1.0, 2.0]).add_input::<i64>(&[1], &[3]);
    test.add_output::<f32>(&[3], &[0.0; 3]).run_expect_failure("invalid expand shape");
}

/// A shape shorter than the input keeps the input's leading dimensions; a dimension of 0 gives an empty output; a
/// negative dimension is refused by the kernel (026 T374).
#[test]
fn expand_to_a_shorter_shape_an_empty_one_and_a_negative_one() {
    expand_at::<i32>(13, &[2, 1], &[1, 2], &[3], &[2, 3], &[1, 1, 1, 2, 2, 2]);
    expand_at::<i32>(13, &[2, 1], &[1, 2], &[0], &[2, 0], &[]);
    let mut test = OpTester::with_opset("Expand", 13);
    test.add_input::<f32>(&[2], &[1.0, 2.0]).add_input::<i64>(&[1], &[-2]);
    test.add_output::<f32>(&[2], &[0.0; 2]);
    let err = test.outputs().expect_err("negative");
    assert!(err.contains("invalid expand shape"), "{err}");
}

// Every kernel of the operator in import/runtime-ops.tsv (one per type, 8 to 12 and from 13) at its first and last
// opset, for each element type of contracts/graph-runtime.md.

fn sweep<T: Element>(opset: i64, a: T, b: T) {
    expand_at(opset, &[2, 1], &[a, b], &[2, 2], &[2, 2], &[a, a, b, b]);
}

#[test]
fn every_kernel_runs_at_the_first_and_last_opset_of_its_range_for_each_type() {
    // Under Miri, the kernels of every fourth opset (the first) run.
    for opset in sample([8, 12, 13, LATEST_OPSET], 4) {
        sweep(opset, 1.0f32, 2.0);
        sweep(opset, 1.0f64, 2.0);
        sweep(opset, 1i8, 2);
        sweep(opset, 1i16, 2);
        sweep(opset, 1i32, 2);
        sweep(opset, 1i64, 2);
        sweep(opset, 1u8, 2);
        sweep(opset, 1u16, 2);
        sweep(opset, 1u32, 2);
        sweep(opset, 1u64, 2);
        sweep(opset, true, false);
    }
}
