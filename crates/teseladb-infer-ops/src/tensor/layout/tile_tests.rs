// Origin: ba74210aa29080beebb7860374c942f86107384a5fe82bc21e1373c451b1181c
//! The tests of the original for Tile (026 T243, FR-117, FR-128), translated from its tests on the CPU
//! (`test/providers/cpu/tensor/tile_op_test.cc`): `RunTest` computes each expected output from the input as the
//! original does, and runs at the original tester's default opset; the large shapes it runs on other providers run
//! here on the CPU. Those of strings and of 16-bit floats stay out with their types. After them, one test runs every
//! kernel of `import/runtime-ops.tsv` of the operator for each element type.

use teseladb_infer::tensor::Element;

use crate::math::binary::num::Num;
use crate::tests::miri_sample::{Sample, size};
use crate::tests::support::{LATEST_OPSET, ORIGINAL_DEFAULT_OPSET, OpTester};

/// The original's `RunTest` at `opset`: Tile of `0, 1, 2, ...` of `dims` by `repeats` (a weight of the graph when
/// `initializer`), the expected output each output index taken modulo the input's dimensions.
fn run_test_at<T: Num>(opset: i64, dims: &[usize], repeats: &[i64], initializer: bool) {
    let rank = dims.len();
    let input: Vec<T> =
        (0..dims.iter().product::<usize>()).map(|i| T::from_f64(i as f64)).collect();
    let out_dims: Vec<usize> = dims.iter().zip(repeats).map(|(&d, &r)| d * r as usize).collect();
    let (mut in_strides, mut out_strides) = (vec![1; rank], vec![1; rank]);
    for i in (0..rank.saturating_sub(1)).rev() {
        in_strides[i] = dims[i + 1] * in_strides[i + 1];
        out_strides[i] = out_dims[i + 1] * out_strides[i + 1];
    }
    let output: Vec<T> = (0..out_dims.iter().product::<usize>())
        .map(|i| {
            let (mut index, mut remain) = (0, i);
            for j in 0..rank {
                index += (remain / out_strides[j]) % dims[j] * in_strides[j];
                remain %= out_strides[j];
            }
            input[index]
        })
        .collect();
    let mut test = OpTester::with_opset("Tile", opset);
    test.add_input::<T>(dims, &input);
    test.add_input_initializer::<i64>(&[rank], repeats, initializer);
    test.add_output::<T>(&out_dims, &output).run();
}

fn run_test<T: Num>(dims: &[usize], repeats: &[i64], initializer: bool) {
    run_test_at::<T>(ORIGINAL_DEFAULT_OPSET, dims, repeats, initializer);
}

/// The original's `RunTestWrapper`, each run a case of `cases` of as many elements as its output.
fn run_test_wrapper<T: Num>(cases: &mut Sample) {
    let mut run = |dims: &[usize], repeats: &[i64], initializer: bool| {
        let copies: i64 = repeats.iter().product();
        let elements = dims.iter().product::<usize>() * copies as usize;
        if cases.runs(elements) {
            run_test::<T>(dims, repeats, initializer);
        }
    };
    // Zero repeats give an empty output.
    run(&[3], &[0], false);
    run(&[2, 2], &[2, 0], false);
    for initializer in [false, true] {
        run(&[3], &[3], initializer);
        run(&[2, 2], &[2, 1], initializer);
        run(&[2, 3], &[2, 1], initializer);
        run(&[2, 2], &[2, 2], initializer);
        run(&[2, 4], &[2, 2], initializer);
        run(&[2, 1, 3], &[1, 2, 1], initializer);
        run(&[1, 2, 3, 4], &[2, 1, 2, 1], initializer);
        run(&[2, 3, 2, 3, 2], &[2, 1, 2, 1, 2], initializer);
        run(&[2, 1, 3], &[1, 1, 1], initializer);
        run(&[1, 1, 3], &[2, 2, 1], initializer);
        run(&[1, 1, 3], &[3, 1, 1], initializer);
        run(&[2, 1, 3], &[2, 2, 1], initializer);
    }
    // A scalar.
    run(&[], &[], false);
    // The shapes the original runs on other providers.
    run(&[256, 512], &[3, 1], false);
    run(&[258, 257], &[4, 1], false);
    run(&[129, 257], &[5, 1], false);
    run(&[512, 256], &[1, 3], false);
    run(&[257, 258], &[2, 2], false);
    run(&[129, 257], &[3, 2], false);
}

/// The runs of the original's `RunTestWrapper` for one type.
const WRAPPER_RUNS: usize = 33;
/// Under Miri, every this many runs of the wrapper of at most [`WRAPPER_MIRI_ELEMENTS`] output elements run.
const WRAPPER_MIRI_STRIDE: usize = 45;
/// The largest output of a run of the wrapper under Miri.
const WRAPPER_MIRI_ELEMENTS: usize = 64;

#[test]
fn tile_float_double_and_integer_types() {
    let mut cases = Sample::small(WRAPPER_MIRI_STRIDE, WRAPPER_MIRI_ELEMENTS);
    run_test_wrapper::<f32>(&mut cases);
    run_test_wrapper::<f64>(&mut cases);
    run_test_wrapper::<i8>(&mut cases);
    run_test_wrapper::<u8>(&mut cases);
    run_test_wrapper::<i16>(&mut cases);
    run_test_wrapper::<u16>(&mut cases);
    run_test_wrapper::<i32>(&mut cases);
    run_test_wrapper::<u32>(&mut cases);
    run_test_wrapper::<i64>(&mut cases);
    run_test_wrapper::<u64>(&mut cases);
    assert_eq!(cases.offered(), 10 * WRAPPER_RUNS);
}

/// The original's `RunTestForBool`.
fn run_bool(x: &[bool], dims: &[usize], repeats: &[i64], y: &[bool], out_dims: &[usize]) {
    let mut test = OpTester::with_opset("Tile", ORIGINAL_DEFAULT_OPSET);
    test.add_input::<bool>(dims, x).add_input::<i64>(&[repeats.len()], repeats);
    test.add_output::<bool>(out_dims, y).run();
}

#[test]
fn tile_bool_type() {
    let (t, f) = (true, false);
    run_bool(&[t, f, t], &[3], &[0], &[], &[0]);
    run_bool(&[t, f, t, f], &[2, 2], &[2, 0], &[], &[4, 0]);
    run_bool(&[t, f, t], &[3], &[3], &[t, f, t, t, f, t, t, f, t], &[9]);
    run_bool(&[t, f, t, f], &[2, 2], &[2, 1], &[t, f, t, f, t, f, t, f], &[4, 2]);
    let y = [t, f, t, f, t, f, t, f, t, f, t, f, t, f, t, f];
    run_bool(&[t, f, t, f], &[2, 2], &[2, 2], &y, &[4, 4]);
    run_bool(
        &[t, f, t, f, t, f],
        &[2, 1, 3],
        &[1, 2, 1],
        &[t, f, t, t, f, t, f, t, f, f, t, f],
        &[2, 2, 3],
    );
    run_bool(&[t, f, t, f, t, t], &[2, 1, 3], &[1, 1, 1], &[t, f, t, f, t, t], &[2, 1, 3]);
    run_bool(&[t, f, t], &[1, 1, 3], &[2, 2, 1], &[t, f, t].repeat(4), &[2, 2, 3]);
    run_bool(&[t, f, t], &[1, 1, 3], &[3, 1, 1], &[t, f, t].repeat(3), &[3, 1, 3]);
    let x = [t, f, t, t, f, t];
    run_bool(&x, &[2, 1, 3], &[1, 2, 1], &x.repeat(2), &[2, 2, 3]);
    run_bool(&x, &[2, 1, 3], &[2, 2, 1], &x.repeat(4), &[4, 2, 3]);
}

/// Tile at opset 13 of `x` of `dims` by `repeats`, which fails with `message`.
fn fails<T: Element>(
    dims: &[usize],
    x: &[T],
    repeats_dims: &[usize],
    repeats: &[i64],
    message: &str,
) {
    let mut test = OpTester::with_opset("Tile", 13);
    test.add_input::<T>(dims, x).add_input::<i64>(repeats_dims, repeats);
    test.add_output::<T>(&vec![0; dims.len()], &[]).run_expect_failure(message);
}

const SIX: [f32; 6] = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0];
const EXCEEDS: &str = "exceeds the supported maximum";

#[test]
fn tile_repeats_must_be_1d_and_match_the_input_rank() {
    fails(&[2, 3], &SIX, &[1, 2], &[1, 1], "must be 1 dimensional");
    fails(&[2, 3], &SIX, &[1], &[1], "same length as the 'input' tensor");
}

#[test]
fn tile_negative_repeats() {
    fails(&[3], &SIX[..3], &[1], &[-1], "Tile repeat value must be non-negative, got: -1");
    fails(&[2, 3], &SIX, &[2], &[2, -3], "Tile repeat value must be non-negative, got: -3");
}

#[test]
fn tile_overflow_repeats() {
    let wraps = 6_148_914_691_236_517_206; // (2^64 + 2) / 3
    fails(&[3], &SIX[..3], &[1], &[wraps], EXCEEDS);
    fails(&[2, 3], &SIX, &[2], &[1, wraps], EXCEEDS);
    fails(&[2, 3], &SIX, &[2], &[4_611_686_018_427_387_904, 1], EXCEEDS);
    fails(&[3], &[1i32, 2, 3], &[1], &[wraps], EXCEEDS);
    fails(&[2], &SIX[..2], &[1], &[i64::MAX], EXCEEDS);
    fails(&[2, 2, 2], &[1.0f32; 8], &[3], &[4_611_686_018_427_387_904, 1, 1], EXCEEDS);
}

#[test]
fn tile_output_size_limit() {
    fails(&[1], &[1.0f32], &[1], &[4_294_967_296], EXCEEDS);
    // A million copies natively, a thousand under Miri.
    run_test::<f32>(&[1], &[size(1_000_000, 1000) as i64], false);
    fails(&[2, 2], &SIX[..4], &[2], &[32768, 32768], EXCEEDS);
    fails(&[1], &[1.0f64], &[1], &[536_870_913], EXCEEDS);
}

// Every kernel of the operator in import/runtime-ops.tsv (6 to 12, and from 13) at its first and last opset (7 at
// least, the first the executor loads), for each element type of its registration (strings stay out).

fn sweep<T: Num>(opset: i64) {
    run_test_at::<T>(opset, &[2, 1], &[1, 2], false);
}

#[test]
fn every_kernel_runs_at_the_first_and_last_opset_of_its_range_for_each_type() {
    for opset in [7, 12, 13, LATEST_OPSET] {
        sweep::<f32>(opset);
        sweep::<f64>(opset);
        sweep::<i8>(opset);
        sweep::<i16>(opset);
        sweep::<i32>(opset);
        sweep::<i64>(opset);
        sweep::<u8>(opset);
        sweep::<u16>(opset);
        sweep::<u32>(opset);
        sweep::<u64>(opset);
        run_bool(&[true, false], &[2, 1], &[1, 2], &[true, true, false, false], &[2, 2]);
    }
}
