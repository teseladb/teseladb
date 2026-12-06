// Origin: bca5d57afe4bb986fc1a7fa82b3f312d1873b9341537a97228ad8fc0b7bbe3c7
// Origin: 5d22b123fcf51c45a8839d8a004c789a8943c16d4a7945f6ddb54cf66b8dc255
// Origin: b70f4ce9443a4856f5f12d4b14030be29d7e7a287e10dddad35a4b1cf072814e
// Origin: 344610aedcc2d2573edd647ffa5656c02121618ac4a562708929b64e2fcd116d
//! The tests of the original for the shape and layout operators (026 T243, FR-117, FR-128), translated from its tests
//! on the CPU (`test/providers/cpu/tensor`, and `nn` for Flatten): Shape, Size, Identity and Flatten so far; Flatten's
//! model test runs a model file of the original's test data and stays out. The cases of strings, sequences and
//! optional values stay out with their types, outside contracts/graph-runtime.md. After them, one test runs every
//! kernel of `import/runtime-ops.tsv` of these operators, each version range at its first and last opset and each
//! element type.

use teseladb_infer::tensor::{DataType, Element};

use crate::tests::miri_sample::Sample;
use crate::tests::support::{LATEST_OPSET, ORIGINAL_DEFAULT_OPSET, OpTester};

/// The last opset the executor loads, the end of an open version range in the sweep.
const L: i64 = LATEST_OPSET;

// Shape.

/// The original's TestShape: Shape of `data` of shape `shape` is `shape`.
fn test_shape<T: Element>(data: &[T], shape: &[usize]) {
    let mut test = OpTester::with_opset("Shape", ORIGINAL_DEFAULT_OPSET);
    test.add_input::<T>(shape, data);
    let dims: Vec<i64> = shape.iter().map(|&d| d as i64).collect();
    test.add_output::<i64>(&[shape.len()], &dims);
    test.run();
}

/// `values` as elements of `T`, each one small enough for every numeric type.
fn small<T: Element + TryFrom<u8>>(values: impl Iterator<Item = u8>) -> Vec<T> {
    values.map(|v| T::try_from(v).ok().expect("a small value fits every numeric type")).collect()
}

fn twelve<T: Element + TryFrom<u8>>() -> Vec<T> {
    small(1..=12)
}

#[test]
fn shape_test_bool() {
    test_shape::<bool>(&[true, true, false, false, true, false], &[2, 3]);
}

#[test]
fn shape_test_of_each_numeric_type() {
    test_shape::<f32>(&twelve::<f32>(), &[2, 6]);
    test_shape::<f64>(&twelve::<f64>(), &[6, 2]);
    test_shape::<i8>(&twelve::<i8>(), &[3, 4]);
    test_shape::<i16>(&twelve::<i16>(), &[3, 4]);
    test_shape::<i32>(&twelve::<i32>(), &[4, 3]);
    test_shape::<i64>(&twelve::<i64>(), &[1, 12]);
    test_shape::<u8>(&twelve::<u8>(), &[12, 1]);
    test_shape::<u16>(&twelve::<u16>(), &[1, 12]);
    test_shape::<u32>(&twelve::<u32>(), &[12, 1]);
    test_shape::<u64>(&twelve::<u64>(), &[1, 12]);
}

/// Shape at `opset` of the original's 1x2x2 input with `start` and `end` when given.
fn shape_slice(opset: i64, start: Option<i64>, end: Option<i64>, expected: &[i64]) {
    let mut test = OpTester::with_opset("Shape", opset);
    if let Some(start) = start {
        test.add_attribute_int("start", start);
    }
    if let Some(end) = end {
        test.add_attribute_int("end", end);
    }
    test.add_input::<i32>(&[1, 2, 2], &[1, 2, 3, 4]);
    test.add_output::<i64>(&[expected.len()], expected);
    test.run();
}

#[test]
fn shape_opset_default() {
    for opset in [15, 19, 21, 23] {
        shape_slice(opset, None, None, &[1, 2, 2]);
    }
}

#[test]
fn shape_opset15_start_and_end() {
    shape_slice(15, Some(1), None, &[2, 2]);
    shape_slice(15, None, Some(2), &[1, 2]);
    shape_slice(15, Some(1), Some(2), &[2]);
    shape_slice(15, Some(-2), Some(-1), &[2]);
    shape_slice(15, Some(2), Some(2), &[]);
}

// Size.

/// The original's TestSizeOp: Size of a tensor of `dims` is a scalar, the product of `dims`.
fn test_size<T: Element + Default>(dims: &[usize]) {
    let count: usize = dims.iter().product();
    let mut test = OpTester::with_opset("Size", ORIGINAL_DEFAULT_OPSET);
    test.add_input::<T>(dims, &vec![T::default(); count]);
    test.add_output::<i64>(&[], &[count as i64]);
    test.run();
}

#[test]
fn size_of_float_and_int_tensors() {
    test_size::<f32>(&[1000]);
    test_size::<f32>(&[3, 3]);
    test_size::<f32>(&[3, 3, 4]);
    test_size::<i32>(&[3, 3]);
    test_size::<i32>(&[]);
}

// Identity.

#[test]
fn identity_float_type() {
    let mut test = OpTester::with_opset("Identity", 9);
    test.add_input::<f32>(&[2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_output::<f32>(&[2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.run();
}

// Flatten: the original's FlattenOpTest runs at opset 11.

const DATA1: [f32; 16] =
    [0.0, 0.1, 0.2, 0.3, 1.0, 1.1, 1.2, 1.3, 2.0, 2.1, 2.2, 2.3, 3.0, 3.1, 3.2, 3.3];

/// Flatten at opset 11 of `x` of `dims` with `axis` when given, against `x` of `out`.
fn flatten<T: Element>(axis: Option<i64>, dims: &[usize], x: &[T], out: &[usize]) -> OpTester {
    let mut test = OpTester::with_opset("Flatten", 11);
    if let Some(axis) = axis {
        test.add_attribute_int("axis", axis);
    }
    test.add_input::<T>(dims, x).add_output::<T>(out, x);
    test
}

#[test]
fn flatten_axis0_default_axis3_axis4_and_neg_axis3() {
    let data0 = [1.0f32; 120];
    flatten(Some(0), &[2, 3, 4, 5], &data0, &[1, 120]).run();
    flatten(None, &[2, 3, 4, 5], &data0, &[2, 60]).run();
    flatten(Some(3), &[2, 3, 4, 5], &data0, &[24, 5]).run();
    flatten(Some(4), &[1, 2, 4, 2], &DATA1, &[16, 1]).run();
    flatten(Some(-1), &[2, 3, 4, 5], &data0, &[24, 5]).run();
}

#[test]
fn flatten_axis2_bool() {
    let x = [
        false, true, false, true, true, false, true, false, false, false, false, true, true, false,
        true, true, true, false, false, true, true, true, false, true,
    ];
    flatten(Some(2), &[2, 2, 2, 3], &x, &[4, 6]).run();
}

// The original's message comes from the format's shape inference, which the tester here does not run; the kernel
// refuses the axis with its own.
#[test]
fn flatten_invalid_axis() {
    flatten(Some(5), &[1, 2, 4, 2], &DATA1, &[1, 16]).run_expect_failure("axis");
}

// Every kernel of these operators in import/runtime-ops.tsv, each version range at its first and last opset (7 at
// least, the first the executor loads) and each element type of contracts/graph-runtime.md.

/// A version range: closed, or open at its end.
type Range = (i64, Option<i64>);

const FIRST_OPSET: i64 = 7;

const ROWS: &[(&str, &[Range])] = &[
    ("Identity", &[(1, Some(12)), (13, Some(13)), (14, Some(15)), (16, Some(18))]),
    ("Identity", &[(19, Some(20)), (21, Some(22)), (23, Some(23)), (24, Some(24)), (25, None)]),
    ("Shape", &[(1, Some(12)), (13, Some(14)), (15, Some(18)), (19, Some(20)), (21, Some(22))]),
    ("Shape", &[(23, Some(23)), (24, Some(24)), (25, None)]),
    ("Size", &[(1, Some(12)), (13, Some(18)), (19, Some(20)), (21, Some(22)), (23, Some(23))]),
    ("Size", &[(24, Some(24)), (25, None)]),
    ("Flatten", &[(1, Some(8)), (9, Some(10)), (11, Some(12)), (13, Some(20)), (21, Some(22))]),
    ("Flatten", &[(23, Some(23)), (24, Some(24)), (25, None)]),
];

/// Runs `op` at `opset` on a 2x3 tensor of `T`.
fn sweep<T: Element + TryFrom<u8>>(op: &'static str, opset: i64) {
    let x: Vec<T> = small(0..6);
    let mut test = OpTester::with_opset(op, opset);
    test.add_input::<T>(&[2, 3], &x);
    match op {
        "Identity" | "Flatten" => test.add_output::<T>(&[2, 3], &x),
        "Shape" => test.add_output::<i64>(&[2], &[2, 3]),
        _ => test.add_output::<i64>(&[], &[6]),
    };
    test.run();
}

fn sweep_bool(op: &'static str, opset: i64) {
    let x = [true, false, true, false, false, true];
    let mut test = OpTester::with_opset(op, opset);
    test.add_input::<bool>(&[2, 3], &x);
    match op {
        "Identity" | "Flatten" => test.add_output::<bool>(&[2, 3], &x),
        "Shape" => test.add_output::<i64>(&[2], &[2, 3]),
        _ => test.add_output::<i64>(&[], &[6]),
    };
    test.run();
}

/// Under Miri, every this many kernels of the sweep run.
const SWEEP_MIRI_STRIDE: usize = 41;

#[test]
fn every_kernel_runs_at_the_first_and_last_opset_of_its_range_for_each_type() {
    let mut cases = Sample::new(SWEEP_MIRI_STRIDE);
    for &(op, ranges) in ROWS {
        for &(since, until) in ranges {
            let first = since.max(FIRST_OPSET);
            let last = until.unwrap_or(L);
            for opset in [first, last] {
                for dtype in DataType::ALL.into_iter().filter(|_| cases.next()) {
                    match dtype {
                        DataType::F32 => sweep::<f32>(op, opset),
                        DataType::F64 => sweep::<f64>(op, opset),
                        DataType::I8 => sweep::<i8>(op, opset),
                        DataType::I16 => sweep::<i16>(op, opset),
                        DataType::I32 => sweep::<i32>(op, opset),
                        DataType::I64 => sweep::<i64>(op, opset),
                        DataType::U8 => sweep::<u8>(op, opset),
                        DataType::U16 => sweep::<u16>(op, opset),
                        DataType::U32 => sweep::<u32>(op, opset),
                        DataType::U64 => sweep::<u64>(op, opset),
                        DataType::Bool => sweep_bool(op, opset),
                    }
                }
            }
        }
    }
    let ranges: usize = ROWS.iter().map(|(_, ranges)| ranges.len()).sum();
    assert_eq!(cases.offered(), ranges * 2 * DataType::ALL.len());
}
