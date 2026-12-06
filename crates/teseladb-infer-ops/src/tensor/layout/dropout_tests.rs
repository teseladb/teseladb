// Origin: 37bb90c569a06bf5e66bd1bc461982dd3d9e57b6b260681cc8b7b9bffcd288d5
//! The tests of the original for Dropout (026 T243, FR-117, FR-128), translated from its tests on the CPU
//! (`test/providers/cpu/nn/dropout_op_test.cc`), all of them. After them, the kernels of opset 12 on: inference copies
//! the input with a mask of trues, and training with a seed draws the mask as the original's Linux build does
//! (`minstd_rand0` seeded with the seed, a float in [0, 1) per element kept when not below the ratio), each kept
//! element divided by `1 - ratio`. Last, one test runs every kernel of `import/runtime-ops.tsv` of the operator.

use crate::math::binary::num::Num;
use crate::tests::miri_sample::sample;
use crate::tests::support::{LATEST_OPSET, OpTester, RandomValueGenerator};

#[test]
fn opset_7_and_10() {
    let mut test = OpTester::with_opset("Dropout", 7);
    test.add_input::<f32>(&[2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_output::<f32>(&[2, 2], &[1.0, 2.0, 3.0, 4.0]).run();
    let mut test = OpTester::with_opset("Dropout", 10);
    test.add_input::<f32>(&[2, 2], &[1.0, 2.0, 3.0, 5.0]);
    test.add_output::<f32>(&[2, 2], &[1.0, 2.0, 3.0, 5.0]).run();
}

#[test]
fn with_optional_output_opset_10() {
    let mut test = OpTester::with_opset("Dropout", 10);
    test.add_input::<f32>(&[2, 2], &[1.0, 2.0, 3.0, 5.0]);
    test.add_output::<f32>(&[2, 2], &[1.0, 2.0, 3.0, 5.0]);
    test.add_output::<bool>(&[2, 2], &[false; 4]).run();
}

#[test]
fn with_optional_output_opset_7() {
    // At opset 7 the mask has the input's type; from opset 10 it is bool.
    let mut test = OpTester::with_opset("Dropout", 7);
    test.add_input::<f32>(&[2, 2], &[1.0, 2.0, 3.0, 5.0]);
    test.add_output::<f32>(&[2, 2], &[1.0, 2.0, 3.0, 5.0]);
    test.add_output::<f32>(&[2, 2], &[0.0; 4]).run();
}

// Not in the original's kernel tests: the kernels of opset 12 on, through them.

#[test]
fn inference_and_a_zero_ratio_copy_the_input_with_a_mask_of_trues() {
    let x = [1.0f32, -2.0, 3.0, 4.5];
    let mut test = OpTester::with_opset("Dropout", 13);
    test.add_input::<f32>(&[4], &x).add_input::<f32>(&[], &[0.7]);
    test.add_output::<f32>(&[4], &x).add_output::<bool>(&[4], &[true; 4]).run();
    let mut test = OpTester::with_opset("Dropout", 22);
    test.add_input::<f32>(&[4], &x).add_input::<f32>(&[], &[0.0]).add_input(&[], &[true]);
    test.add_output::<f32>(&[4], &x).add_output::<bool>(&[4], &[true; 4]).run();
}

#[test]
fn training_draws_the_mask_from_the_seed_as_the_original_on_linux() {
    const N: usize = 64;
    let (seed, ratio) = (2345u32, 0.5f32);
    let mask: Vec<bool> =
        RandomValueGenerator::new(seed).uniform(N, 0.0, 1.0).iter().map(|&u| u >= ratio).collect();
    assert!(mask.contains(&true) && mask.contains(&false), "the draw keeps some and drops some");
    let x: Vec<f64> = (1..=N).map(|i| i as f64).collect();
    let scale = f64::from(1.0f32 - ratio);
    let y: Vec<f64> = x.iter().zip(&mask).map(|(&v, &m)| if m { v / scale } else { 0.0 }).collect();
    let mut test = OpTester::with_opset("Dropout", 22);
    test.add_attribute_int("seed", i64::from(seed));
    test.add_input::<f64>(&[N], &x).add_input::<f32>(&[], &[ratio]).add_input(&[], &[true]);
    test.add_output::<f64>(&[N], &y).add_output::<bool>(&[N], &mask).run();
}

#[test]
fn training_without_a_seed_draws_from_seed_0() {
    // The original seeds from the clock; the kernels here read no clock and keep no state (026 FR-007).
    const N: usize = 16;
    let mask: Vec<bool> =
        RandomValueGenerator::new(0).uniform(N, 0.0, 1.0).iter().map(|&u| u >= 0.5).collect();
    let y: Vec<f32> = mask.iter().map(|&m| if m { 2.0 } else { 0.0 }).collect();
    let mut test = OpTester::with_opset("Dropout", 13);
    test.add_input::<f32>(&[N], &[1.0; N]).add_input::<f32>(&[], &[0.5]).add_input(&[], &[true]);
    test.add_output::<f32>(&[N], &y).add_output::<bool>(&[N], &mask).run();
}

#[test]
fn dropout_refuses_a_ratio_out_of_range_or_of_several_values() {
    let run = |ratio_dims: &[usize], ratio: &[f32], message: &str| {
        let mut test = OpTester::with_opset("Dropout", 13);
        test.add_input::<f32>(&[2], &[1.0, 2.0]).add_input::<f32>(ratio_dims, ratio);
        test.add_output::<f32>(&[2], &[1.0, 2.0]).run_expect_failure(message);
    };
    run(&[], &[1.0], "ratio must be in the range [0, 1)");
    run(&[2], &[0.1, 0.2], "ratio input should have a single value.");
}

// Every kernel of the operator in import/runtime-ops.tsv at its first and last opset, for each of its pairs of data
// and ratio types (float and double; the 16-bit float of opsets 7 to 11 stays out with its type).

fn copy_at<T: Num>(opset: i64) {
    let x = [T::from_f64(1.0), T::from_f64(2.0)];
    let mut test = OpTester::with_opset("Dropout", opset);
    test.add_input::<T>(&[2], &x).add_output::<T>(&[2], &x).run();
}

fn pair_at<T: Num, R: Num>(opset: i64) {
    let x = [T::from_f64(1.0), T::from_f64(2.0)];
    let mut test = OpTester::with_opset("Dropout", opset);
    test.add_input::<T>(&[2], &x).add_input::<R>(&[], &[R::from_f64(0.25)]);
    test.add_input::<bool>(&[], &[false]);
    test.add_output::<T>(&[2], &x).add_output::<bool>(&[2], &[true; 2]).run();
}

fn pairs_at(opset: i64) {
    pair_at::<f32, f32>(opset);
    pair_at::<f32, f64>(opset);
    pair_at::<f64, f32>(opset);
    pair_at::<f64, f64>(opset);
}

#[test]
fn every_kernel_runs_at_the_first_and_last_opset_of_its_range_for_each_type() {
    // Under Miri, the kernels of every third opset run.
    for opset in sample([7, 9, 10, 11], 3) {
        copy_at::<f32>(opset);
        copy_at::<f64>(opset);
    }
    for opset in sample([12, 13, 21, 22, LATEST_OPSET], 3) {
        pairs_at(opset);
    }
}
