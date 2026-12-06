// Origin: ac675af823d1c67773d54f223e96b0f2238a1a0fc26c874875a6d16a6ef1bd30
//! The tests of the original for Cast (026 T243, FR-117, FR-128), translated from its tests on the CPU
//! (`test/providers/cpu/tensor/cast_op_test.cc`) at the opset of its `TestCastOp`, 21. `NonStringTypes` runs every
//! pair of the types of contracts/graph-runtime.md; the tests of strings, 16-bit floats, float8, int4, int2 and
//! float4, those of other providers (WebGPU, CUDA) and the host arithmetic of the CUDA grid
//! (`CastKernel_Int64IndexArithmetic_NoOverflow`, which runs no kernel) stay out. After them, one test runs every kernel
//! of `import/runtime-ops.tsv` of the operator at the first and last opset of its range.

use teseladb_infer::tensor::Element;

use crate::tests::miri_sample::{Sample, size};
use crate::tests::support::{LATEST_OPSET, OpTester};

/// The opset of the original's `TestCastOp` unless a test names one.
const OPSET: i64 = 21;

/// The original's `TestCastOp` at `opset`: Cast of `input` of `dims` to `D`, whose output is `output`.
fn cast_at<S: Element, D: Element>(
    opset: i64,
    dims: &[usize],
    input: &[S],
    output: &[D],
) -> OpTester {
    let mut test = OpTester::with_opset("Cast", opset);
    test.add_attribute_int("to", i64::from(D::DATA_TYPE.format_code()));
    test.add_input::<S>(dims, input).add_output::<D>(dims, output);
    test
}

fn cast<S: Element, D: Element>(dims: &[usize], input: &[S], output: &[D]) {
    cast_at(OPSET, dims, input, output).run();
}

/// A type of `NonStringTypes`, made from an int as the original's `static_cast` makes it.
trait FromInt: Element {
    fn from_int(value: i64) -> Self;
    fn is_bool() -> bool {
        false
    }
}

macro_rules! from_int {
    ($($t:ty),*) => {
        $(impl FromInt for $t {
            fn from_int(value: i64) -> $t {
                value as $t
            }
        })*
    };
}
from_int!(f32, f64, u8, u16, u32, u64, i8, i16, i32, i64);

impl FromInt for bool {
    fn from_int(value: i64) -> bool {
        value != 0
    }
    fn is_bool() -> bool {
        true
    }
}

/// The original's `CastNonStringTester` for `S` to `D`: 0 to 11 twice, of dimensions 2, 3, 2, 2. Every value is exact
/// in every type, so the expected output is the int cast to the source type and then to the destination type.
fn non_string<S: FromInt, D: FromInt>() {
    let ints: Vec<i64> = (0..12).chain(0..12).collect();
    let input: Vec<S> = ints.iter().map(|&i| S::from_int(i)).collect();
    let through_source = |i: i64| if S::is_bool() { i64::from(i != 0) } else { i };
    let output: Vec<D> = ints.iter().map(|&i| D::from_int(through_source(i))).collect();
    cast::<S, D>(&[2, 3, 2, 2], &input, &output);
}

/// Runs `$run::<S, D>$args` for each destination type of every source type `S`, each pair a case of the walk
/// `$cases` ([`Sample`]).
macro_rules! each_pair {
    ($cases:ident, $run:ident $args:tt; $($s:ty),*) => {
        $(
            each_pair!(@to $cases, $run $args, $s; bool, f32, f64, u8, u16, u32, u64, i8, i16, i32, i64);
        )*
    };
    (@to $cases:ident, $run:ident $args:tt, $s:ty; $($d:ty),*) => {
        $(if $cases.next() {
            $run::<$s, $d> $args;
        })*
    };
}

/// The element types of the executor, each one a source and a destination of a cast.
const TYPES: usize = 11;
/// Under Miri, every this many pairs of types run.
const PAIRS_MIRI_STRIDE: usize = 11;
/// Under Miri, every this many pairs of types and opsets of the sweep run.
const SWEEP_MIRI_STRIDE: usize = 97;

#[test]
fn cast_non_string_types() {
    let mut cases = Sample::new(PAIRS_MIRI_STRIDE);
    each_pair!(cases, non_string(); bool, f32, f64, u8, u16, u32, u64, i8, i16, i32, i64);
    assert_eq!(cases.offered(), TYPES * TYPES);
}

#[test]
fn cast_kernel_correctness_moderate_size() {
    // 2^24 elements, 2^10 under Miri.
    let elements = size(1 << 24, 1 << 10);
    let input: Vec<f32> = (0..elements).map(|i| (i % 1000) as f32).collect();
    let expected: Vec<i32> = (0..elements).map(|i| (i % 1000) as i32).collect();
    let mut test = OpTester::with_opset("Cast", OPSET);
    // The input, the expected output and the output, of four bytes each.
    test.set_job_memory(3 * 4 * elements);
    test.add_attribute_int("to", i64::from(i32::DATA_TYPE.format_code()));
    test.add_input::<f32>(&[elements], &input).add_output::<i32>(&[elements], &expected).run();
}

#[test]
fn cast_float32_to_int64() {
    let input = [
        1_099_511_627_776.0f32,
        -1_099_511_627_776.0,
        140_737_488_355_328.0,
        -140_737_488_355_328.0,
    ];
    let input = [&input[..], &[9_007_199_254_740_992.0, 0.0, 1.5, -1.5]].concat();
    let expected = [
        1_099_511_627_776i64,
        -1_099_511_627_776,
        140_737_488_355_328,
        -140_737_488_355_328,
        9_007_199_254_740_992.0f32 as i64,
        0,
        1,
        -1,
    ];
    cast::<f32, i64>(&[8], &input, &expected);
    let input = [8_589_934_592.0f32, 17_179_869_184.0, 4_294_967_296.0, -4_294_967_296.0];
    let expected = [8_589_934_592i64, 17_179_869_184, 4_294_967_296, -4_294_967_296];
    cast::<f32, i64>(&[4], &input, &expected);
    let expected = [
        36_028_797_018_963_968i64,
        -36_028_797_018_963_968,
        1_152_921_504_606_846_976,
        -1_152_921_504_606_846_976,
        4_611_686_018_427_387_904,
        -4_611_686_018_427_387_904,
        18_014_398_509_481_984,
        -18_014_398_509_481_984,
    ];
    let input: Vec<f32> = expected.iter().map(|&v| v as f32).collect();
    cast::<f32, i64>(&[8], &input, &expected);
    let input = [8_388_608.0f32, 8_388_609.0, -8_388_609.0, 16_777_215.0];
    cast::<f32, i64>(&[4], &input, &[8_388_608, 8_388_609, -8_388_609, 16_777_215]);
    cast::<f32, i64>(&[4], &[0.5, -0.5, 0.999, 1e-20], &[0, 0, 0, 0]);
    cast::<f32, i64>(&[4], &[0.0, -0.0, 1.0, -1.0], &[0, 0, 1, -1]);
    cast::<f32, i64>(&[2], &[1.5, -2.5], &[1, -2]);
    let input =
        [4_294_967_296.0f32, -4_294_967_296.0, 8_589_934_592.0, 1.0, -1.0, 1_099_511_627_776.0];
    let expected = [4_294_967_296i64, -4_294_967_296, 8_589_934_592, 1, -1, 1_099_511_627_776];
    cast::<f32, i64>(&[6], &input, &expected);
}

#[test]
fn cast_int32_uint32_and_bool_to_int64() {
    let input = [0, 1, -1, i32::MAX, i32::MIN, -12345, 32767, -32768];
    let expected = [0i64, 1, -1, 2_147_483_647, -2_147_483_648, -12345, 32767, -32768];
    cast::<i32, i64>(&[8], &input, &expected);
    let input = [0u32, 1, 0x8000_0000, u32::MAX, 123_456, 0x7FFF_FFFF, 0xFFFF_FFFE, 0xC000_0000];
    let expected = [
        0i64,
        1,
        2_147_483_648,
        4_294_967_295,
        123_456,
        2_147_483_647,
        4_294_967_294,
        3_221_225_472,
    ];
    cast::<u32, i64>(&[8], &input, &expected);
    cast::<bool, i64>(&[4], &[false, true, true, false], &[0, 1, 1, 0]);
    cast::<i32, i64>(&[2], &[-1, i32::MIN], &[-1, -2_147_483_648]);
    cast::<u32, i64>(&[2], &[0x8000_0000, u32::MAX], &[2_147_483_648, 4_294_967_295]);
    cast::<i32, i64>(&[5], &[0, -1, 1, i32::MIN, 42], &[0, -1, 1, -2_147_483_648, 42]);
}

#[test]
fn cast_refuses_saturate_off_and_a_round_mode_for_its_types() {
    let mut test = cast_at::<f32, i32>(21, &[1], &[1.0], &[1]);
    test.add_attribute_int("saturate", 0);
    test.run_expect_failure("Attribute saturate is only used for cast to float 8 types.");
    let mut test = cast_at::<f32, i32>(24, &[1], &[1.0], &[1]);
    test.add_attribute_string("round_mode", "down");
    test.run_expect_failure("Attribute round_mode is only used for cast to float8e8m0.");
    let mut test = cast_at::<f32, i32>(24, &[1], &[1.0], &[1]);
    test.add_attribute_string("round_mode", "sideways");
    test.run_expect_failure("Attribute round_mode must be 'up', 'down', or 'nearest'.");
}

// Every kernel of the operator in import/runtime-ops.tsv (6 to 12, 13 to 18, 19 to 20, 21 to 22, 23, 24 and from 25)
// at its first and last opset (7 at least, the first the executor loads), for each type of its registration as the
// source and as the destination.

fn sweep<S: FromInt, D: FromInt>(opset: i64) {
    let ints = [0i64, 1, 2, 3];
    let input: Vec<S> = ints.iter().map(|&i| S::from_int(i)).collect();
    let through_source = |i: i64| if S::is_bool() { i64::from(i != 0) } else { i };
    let output: Vec<D> = ints.iter().map(|&i| D::from_int(through_source(i))).collect();
    cast_at::<S, D>(opset, &[2, 2], &input, &output).run();
}

#[test]
fn every_kernel_runs_at_the_first_and_last_opset_of_its_range_for_each_type() {
    let opsets = [7, 12, 13, 18, 19, 20, 21, 22, 23, 24, 25, LATEST_OPSET];
    let mut cases = Sample::new(SWEEP_MIRI_STRIDE);
    for opset in opsets {
        each_pair!(cases, sweep(opset); bool, f32, f64, u8, u16, u32, u64, i8, i16, i32, i64);
    }
    assert_eq!(cases.offered(), opsets.len() * TYPES * TYPES);
}
