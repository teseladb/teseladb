// Origin: 2c4b00afd6aed320cb7205b936faa091d4ff3397a1ee7fd7b07e3d82dfec28e0
// Origin: 0397da63c1a4f1b9ff4a5fb55e7adb59d48ad95dd3c625ef2f47e912bad1b538
// Origin: 354f55244ee6c33abc92f2effe301329d8d355881d3b4126d0bf8e78e25c3b3c
//! The tests of the original for Reshape, Squeeze and Unsqueeze (026 T243, FR-117, FR-128), translated from its tests
//! on the CPU (`test/providers/cpu/tensor`): those of other providers, of 16-bit floats and of strings stay out with
//! their types, and so does the test of the shape helper alone (`ReshapeHelper_RejectsRequestedShapeOverflow`), whose
//! check the kernel's own test below takes. Reshape at opset 1 to 4 (shape as an attribute) is below the first opset
//! the executor loads. Where the original's message comes from the format's shape inference, which the tester here
//! does not run, the kernel refuses the input with its own. After them, one test runs every kernel of
//! `import/runtime-ops.tsv` of these operators, each version range at its first and last opset and each element type.

use teseladb_infer::tensor::{DataType, Element};

use crate::tests::miri_sample::Sample;
use crate::tests::support::{LATEST_OPSET, ORIGINAL_DEFAULT_OPSET, OpTester};

/// The opset of the original's tests that name none.
const D: i64 = ORIGINAL_DEFAULT_OPSET;
/// The message of a shape the input cannot take.
const CANNOT_RESHAPE: &str = "The input tensor cannot be reshaped to the requested shape";

// Reshape.

/// Reshape at `opset` of ones of `dims` to `shape` (a weight of the graph when `shape_is_initializer` holds), with
/// `allowzero` when given.
fn reshape(
    opset: i64,
    dims: &[usize],
    shape: &[i64],
    shape_is_initializer: bool,
    allowzero: Option<i64>,
    out: &[usize],
) -> OpTester {
    let count: usize = dims.iter().product();
    let mut test = OpTester::with_opset("Reshape", opset);
    test.add_input::<f32>(dims, &vec![1.0; count]);
    test.add_input_initializer::<i64>(&[shape.len()], shape, shape_is_initializer);
    if let Some(allowzero) = allowzero {
        test.add_attribute_int("allowzero", allowzero);
    }
    test.add_output::<f32>(out, &vec![1.0; out.iter().product()]);
    test
}

#[test]
fn reshape_with_and_without_initializer() {
    reshape(D, &[2, 3], &[-1, 0, 2], false, None, &[1, 3, 2]).run();
    reshape(D, &[2, 3], &[-1, 0, 2], true, None, &[1, 3, 2]).run();
}

#[test]
fn reshape_with_empty_dim() {
    reshape(D, &[1, 1, 1], &[], true, None, &[]).run();
}

#[test]
fn reshape_with_empty_input() {
    reshape(D, &[0, 10], &[0, 10, 1], false, None, &[0, 10, 1]).run();
}

#[test]
fn reshape_with_empty_input_and_dynamic_shape() {
    reshape(D, &[1, 0], &[1, 0, -1], false, None, &[1, 0, 1]).run_expect_failure(CANNOT_RESHAPE);
    reshape(D, &[1, 0], &[1, 1, -1], false, None, &[1, 1, 0]).run();
}

#[test]
fn reshape_without_allow_zero() {
    reshape(14, &[2, 3], &[0, 3], false, Some(0), &[2, 3]).run();
    reshape(14, &[2, 3, 12], &[2, 3, 3, 4], true, Some(0), &[2, 3, 3, 4]).run();
    reshape(14, &[2, 3, 12], &[0, 3, 3, 4], true, Some(0), &[2, 3, 3, 4]).run();
    reshape(14, &[2, 3, 12], &[0, 0, 3, 4], true, Some(0), &[2, 3, 3, 4]).run();
}

#[test]
fn reshape_with_allow_zero() {
    reshape(14, &[2, 3], &[0, 3], false, Some(1), &[2, 3]).run_expect_failure(CANNOT_RESHAPE);
}

#[test]
fn reshape_empty_input_with_and_without_allow_zero() {
    reshape(D, &[0, 3, 4], &[3, 4, 0], false, None, &[3, 4, 0]).run_expect_failure(CANNOT_RESHAPE);
    reshape(14, &[0, 3, 4], &[3, 4, 0], false, Some(1), &[3, 4, 0]).run();
}

#[test]
fn reshape_allow_zero_with_zero_dim_and_unknown_dim() {
    reshape(14, &[2, 0, 3], &[0, -1], false, Some(1), &[0, 6]).run();
    reshape(14, &[4, 0], &[0, 2, -1], false, Some(1), &[0, 2, 2]).run();
    reshape(14, &[3, 0, 5], &[0, -1], false, Some(1), &[0, 15]).run();
}

#[test]
fn reshape_unknown_dim_with_and_without_allow_zero() {
    reshape(D, &[2, 3], &[-1, 6], false, None, &[1, 6]).run();
    reshape(14, &[2, 3], &[-1, 6], false, Some(1), &[1, 6]).run();
}

#[test]
fn reshape_six_dim_new_shape_and_input_shape() {
    reshape(14, &[8, 8, 8], &[2, 4, 4, 2, 8, 1], true, None, &[2, 4, 4, 2, 8, 1]).run();
    reshape(14, &[2, 4, 4, 2, 8, 1], &[8, 8, 8], true, None, &[8, 8, 8]).run();
}

// Not in the original's kernel tests: the checks of its shape helper, through the kernel.
#[test]
fn reshape_refuses_a_requested_shape_whose_size_overflows() {
    reshape(14, &[1], &[i64::MAX, i64::MAX], false, None, &[1])
        .run_expect_failure("The requested shape has too many elements");
}

#[test]
fn reshape_refuses_two_unknown_dims_and_a_dim_below_minus_one() {
    reshape(14, &[2, 3], &[-1, -1], false, None, &[2, 3])
        .run_expect_failure("At most one dimension can be -1");
    reshape(14, &[2, 3], &[-2, 3], false, None, &[2, 3])
        .run_expect_failure("A dimension cannot be less than -1");
    reshape(14, &[6], &[1, 0], false, None, &[6]).run_expect_failure(
        "The dimension with value zero exceeds the dimension size of the input tensor",
    );
}

// Squeeze.

/// The original's 1x4x1x1x2 input of Squeeze, squeezed to 4x2.
const EIGHT: [f32; 8] = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0];

/// Squeeze at `opset` of `x` of `dims`, with axes as an attribute, as an input (a weight when `initializer` holds),
/// or none, against `x` of `out`.
fn squeeze<T: Element>(
    opset: i64,
    axes: Axes<'_>,
    dims: &[usize],
    x: &[T],
    out: &[usize],
) -> OpTester {
    let mut test = OpTester::with_opset("Squeeze", opset);
    test.add_input::<T>(dims, x);
    match axes {
        Axes::Attribute(axes) => {
            test.add_attribute_ints("axes", axes);
        }
        Axes::Input(axes, initializer) => {
            test.add_input_initializer::<i64>(&[axes.len()], axes, initializer);
        }
        Axes::None => {}
    }
    test.add_output::<T>(out, x);
    test
}

/// Where the axes of Squeeze and Unsqueeze come from.
#[derive(Clone, Copy)]
enum Axes<'a> {
    /// The attribute `axes`, up to opset 12.
    Attribute(&'a [i64]),
    /// The second input, from opset 13, a weight of the graph when the flag holds.
    Input(&'a [i64], bool),
    /// No axes.
    None,
}

#[test]
fn squeeze_1_21_23_and_int32() {
    let ones = [1.0f32; 60];
    squeeze(D, Axes::Attribute(&[0]), &[1, 3, 4, 5], &ones, &[3, 4, 5]).run();
    squeeze(21, Axes::Input(&[0], false), &[1, 3, 4, 5], &ones, &[3, 4, 5]).run();
    squeeze(23, Axes::Input(&[0], false), &[1, 3, 4, 5], &ones, &[3, 4, 5]).run();
    squeeze(D, Axes::Attribute(&[0]), &[1, 3, 4, 5], &[1i32; 60], &[3, 4, 5]).run();
}

#[test]
fn squeeze_empty_axes() {
    squeeze(D, Axes::None, &[1, 1, 4, 1], &[1.0f32; 4], &[4]).run();
    squeeze(D, Axes::None, &[2, 4], &[1.0f32; 8], &[2, 4]).run();
    squeeze(D, Axes::None, &[1, 1, 1, 1], &[1.0f32], &[]).run();
    squeeze(13, Axes::None, &[1, 1, 4, 1], &[1.0f32; 4], &[4]).run();
}

#[test]
fn squeeze_2_unsorted_and_duplicate_axes() {
    for axes in [&[0, 2, 3][..], &[3, 0, 2], &[3, 0, 2, 0, 2, 3]] {
        squeeze(D, Axes::Attribute(axes), &[1, 4, 1, 1, 2], &EIGHT, &[4, 2]).run();
    }
}

#[test]
fn squeeze_bad_axes() {
    squeeze(D, Axes::Attribute(&[0]), &[3, 1, 4, 5], &[1.0f32; 60], &[3, 4, 5])
        .run_expect_failure("Dimension of input 0 must be 1 instead of 3");
}

#[test]
fn squeeze_neg_axis() {
    squeeze(11, Axes::Attribute(&[0, -3, -2]), &[1, 4, 1, 1, 2], &EIGHT, &[4, 2]).run();
}

#[test]
fn squeeze_axes_input() {
    for initializer in [false, true] {
        for axes in [&[0, 2, 3][..], &[0, -3, -2]] {
            squeeze(13, Axes::Input(axes, initializer), &[1, 4, 1, 1, 2], &EIGHT, &[4, 2]).run();
        }
        for axes in [&[0, 2][..], &[0, -2]] {
            squeeze(13, Axes::Input(axes, initializer), &[1, 4, 1, 2], &EIGHT, &[4, 2]).run();
        }
    }
}

// Unsqueeze.

/// Unsqueeze at `opset` of `x` of `dims` with `axes`, against `x` of `out`.
fn unsqueeze<T: Element>(
    opset: i64,
    axes: Axes<'_>,
    dims: &[usize],
    x: &[T],
    out: &[usize],
) -> OpTester {
    let mut test = OpTester::with_opset("Unsqueeze", opset);
    test.add_input::<T>(dims, x);
    match axes {
        Axes::Attribute(axes) => {
            test.add_attribute_ints("axes", axes);
        }
        Axes::Input(axes, initializer) => {
            test.add_input_initializer::<i64>(&[axes.len()], axes, initializer);
        }
        Axes::None => {}
    }
    test.add_output::<T>(out, x);
    test
}

const ONES_24: [f32; 24] = [1.0; 24];

#[test]
fn unsqueeze_1_of_float_int32_and_bool() {
    unsqueeze(D, Axes::Attribute(&[1]), &[2, 3, 4], &ONES_24, &[2, 1, 3, 4]).run();
    unsqueeze(D, Axes::Attribute(&[1]), &[2, 3, 4], &[1i32; 24], &[2, 1, 3, 4]).run();
    let x = [
        true, false, true, false, false, true, false, true, false, true, true, false, true, false,
        false, true, true, true, true, false, true, false, false, true,
    ];
    unsqueeze(D, Axes::Attribute(&[1]), &[2, 3, 4], &x, &[2, 1, 3, 4]).run();
}

#[test]
fn unsqueeze_2_and_3() {
    unsqueeze(D, Axes::Attribute(&[0, 4]), &[2, 3, 4], &ONES_24, &[1, 2, 3, 4, 1]).run();
    unsqueeze(D, Axes::Attribute(&[2, 1, 0]), &[2, 3, 4], &ONES_24, &[1, 1, 1, 2, 3, 4]).run();
}

#[test]
fn unsqueeze_21_and_23() {
    for opset in [21, 23] {
        unsqueeze(opset, Axes::Input(&[0], true), &[], &[1.0f32], &[1]).run();
    }
}

#[test]
fn unsqueeze_scalar() {
    unsqueeze(D, Axes::Attribute(&[0]), &[], &[1.0f32], &[1]).run();
    unsqueeze(11, Axes::Attribute(&[-1]), &[], &[1.0f32], &[1]).run();
    for initializer in [false, true] {
        unsqueeze(13, Axes::Input(&[0], initializer), &[], &[1.0f32], &[1]).run();
        unsqueeze(13, Axes::Input(&[-1], initializer), &[], &[1.0f32], &[1]).run();
    }
}

#[test]
fn unsqueeze_scalar_2() {
    unsqueeze(D, Axes::Attribute(&[0, 1]), &[], &[1.0f32], &[1, 1]).run();
    for initializer in [false, true] {
        unsqueeze(13, Axes::Input(&[0, -1], initializer), &[], &[1.0f32], &[1, 1]).run();
    }
}

#[test]
fn unsqueeze_duplicate() {
    let out = [1, 1, 1, 2, 3, 4];
    unsqueeze(12, Axes::Attribute(&[2, 1, 0, 2]), &[2, 3, 4], &ONES_24, &out)
        .run_expect_failure("'axes' has a duplicate axis");
    unsqueeze(LATEST_OPSET, Axes::Input(&[2, 1, 0, 2], true), &[2, 3, 4], &ONES_24, &out)
        .run_expect_failure("'axes' has a duplicate axis");
}

#[test]
fn unsqueeze_out_of_range() {
    let out = [2, 1, 3, 4];
    unsqueeze(12, Axes::Attribute(&[4]), &[2, 3, 4], &ONES_24, &out)
        .run_expect_failure("axis 4 is not in valid range [-4,3]");
    unsqueeze(LATEST_OPSET, Axes::Input(&[4], true), &[2, 3, 4], &ONES_24, &out)
        .run_expect_failure("axis 4 is not in valid range [-4,3]");
}

#[test]
fn unsqueeze_neg_axis_3() {
    let out = [1, 1, 1, 2, 3, 4];
    unsqueeze(12, Axes::Attribute(&[-4, 1, -6]), &[2, 3, 4], &ONES_24, &out).run();
    for initializer in [false, true] {
        unsqueeze(13, Axes::Input(&[-4, 1, -6], initializer), &[2, 3, 4], &ONES_24, &out).run();
    }
}

#[test]
fn unsqueeze_axes_input() {
    for initializer in [false, true] {
        let out = [2, 1, 3, 4];
        unsqueeze(13, Axes::Input(&[1], initializer), &[2, 3, 4], &[1i32; 24], &out).run();
        let out = [1, 1, 1, 2, 3, 4];
        unsqueeze(13, Axes::Input(&[2, 1, 0], initializer), &[2, 3, 4], &ONES_24, &out).run();
    }
}

// Every kernel of these operators in import/runtime-ops.tsv, each version range at its first and last opset (7 at
// least, the first the executor loads) and each element type of contracts/graph-runtime.md.

/// A version range: closed, or open at its end.
type Range = (i64, Option<i64>);

const FIRST_OPSET: i64 = 7;
const RESHAPE: &[Range] = &[
    (5, Some(12)),
    (13, Some(13)),
    (14, Some(18)),
    (19, Some(20)),
    (21, Some(22)),
    (23, Some(23)),
];
const RESHAPE_LAST: &[Range] = &[(24, Some(24)), (25, None)];
const SQUEEZE: &[Range] = &[
    (1, Some(10)),
    (11, Some(12)),
    (13, Some(20)),
    (21, Some(22)),
    (23, Some(23)),
    (24, Some(24)),
];
const SQUEEZE_LAST: &[Range] = &[(25, None)];

/// Runs `op` at `opset` on a 2x3 tensor of `x`: Reshape to 3x2, Squeeze of a 1x2x3 and Unsqueeze to 2x1x3.
fn sweep<T: Element>(op: &'static str, opset: i64, x: &[T]) {
    let axes =
        |a: &'static [i64]| if opset < 13 { Axes::Attribute(a) } else { Axes::Input(a, false) };
    match op {
        "Reshape" => {
            let mut test = OpTester::with_opset(op, opset);
            test.add_input::<T>(&[2, 3], x).add_input::<i64>(&[2], &[3, 2]);
            test.add_output::<T>(&[3, 2], x).run();
        }
        "Squeeze" => squeeze(opset, axes(&[0]), &[1, 2, 3], x, &[2, 3]).run(),
        _ => unsqueeze(opset, axes(&[1]), &[2, 3], x, &[2, 1, 3]).run(),
    }
}

fn small<T: Element + TryFrom<u8>>() -> Vec<T> {
    (0..6u8).map(|v| T::try_from(v).ok().expect("a small value fits every numeric type")).collect()
}

fn sweep_types(op: &'static str, opset: i64, cases: &mut Sample) {
    for dtype in DataType::ALL.into_iter().filter(|_| cases.next()) {
        match dtype {
            DataType::F32 => sweep::<f32>(op, opset, &small::<f32>()),
            DataType::F64 => sweep::<f64>(op, opset, &small::<f64>()),
            DataType::I8 => sweep::<i8>(op, opset, &small::<i8>()),
            DataType::I16 => sweep::<i16>(op, opset, &small::<i16>()),
            DataType::I32 => sweep::<i32>(op, opset, &small::<i32>()),
            DataType::I64 => sweep::<i64>(op, opset, &small::<i64>()),
            DataType::U8 => sweep::<u8>(op, opset, &small::<u8>()),
            DataType::U16 => sweep::<u16>(op, opset, &small::<u16>()),
            DataType::U32 => sweep::<u32>(op, opset, &small::<u32>()),
            DataType::U64 => sweep::<u64>(op, opset, &small::<u64>()),
            DataType::Bool => sweep::<bool>(op, opset, &[true, false, true, false, false, true]),
        }
    }
}

#[test]
fn every_kernel_runs_at_the_first_and_last_opset_of_its_range_for_each_type() {
    let rows: [(&str, &[Range]); 6] = [
        ("Reshape", RESHAPE),
        ("Reshape", RESHAPE_LAST),
        ("Squeeze", SQUEEZE),
        ("Squeeze", SQUEEZE_LAST),
        ("Unsqueeze", SQUEEZE),
        ("Unsqueeze", SQUEEZE_LAST),
    ];
    let mut cases = Sample::new(SWEEP_MIRI_STRIDE);
    for (op, ranges) in rows {
        for &(since, until) in ranges {
            for opset in [since.max(FIRST_OPSET), until.unwrap_or(LATEST_OPSET)] {
                sweep_types(op, opset, &mut cases);
            }
        }
    }
    let ranges: usize = rows.iter().map(|(_, ranges)| ranges.len()).sum();
    assert_eq!(cases.offered(), ranges * 2 * DataType::ALL.len());
}

/// Under Miri, every this many kernels of the sweep run.
const SWEEP_MIRI_STRIDE: usize = 41;
