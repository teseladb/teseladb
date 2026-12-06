// Origin: f10acf8f972133a4972b6a37529a51fdc6e66be5aad7f390e2941f6aa963bf78
//! The tests of the original for Pad (026 T243, FR-117, FR-128), translated from its tests on the CPU
//! (`test/providers/cpu/tensor/pad_test.cc`). `run_all` is the original's `RunAllOpsetAllDomainPadTests`: the case at
//! opset 10 with attributes (float and double only), then at opsets 11 and 13 with the pads and the value as inputs,
//! for each type of the original's `PadTypes`; its run of the same case on the Pad of the contrib domain belongs to
//! that kernel's own family (T268). The tests of 16-bit floats and those of other providers stay out. After them, one
//! test runs every kernel of `import/runtime-ops.tsv` of the operator at the first and last opset of its range.

use teseladb_infer::tensor::{DataType, Element};

use crate::math::binary::num::Num;
use crate::tests::miri_sample::Sample;
use crate::tests::support::{LATEST_OPSET, OpTester};

/// A case of the original's typed tests, its values written as numbers of any of its types.
struct Case<'a> {
    dims: &'a [usize],
    x: &'a [f64],
    pads: &'a [i64],
    value: f64,
    out: &'a [usize],
    y: &'a [f64],
}

fn typed<T: Num>(values: &[f64]) -> Vec<T> {
    values.iter().map(|&v| T::from_f64(v)).collect()
}

/// The original's `RunOnnxOpsetTypedTest`: the case at `opset` in `mode`, which fails with `failure` when given.
fn run_opset<T: Num>(opset: i64, mode: &str, case: &Case<'_>, failure: Option<&str>) {
    let mut test = OpTester::with_opset("Pad", opset);
    if mode != "constant" {
        test.add_attribute_string("mode", mode);
    }
    test.add_input::<T>(case.dims, &typed::<T>(case.x));
    if opset >= 11 {
        test.add_input::<i64>(&[case.pads.len()], case.pads);
        test.add_input::<T>(&[], &[T::from_f64(case.value)]);
    } else {
        test.add_attribute_ints("pads", case.pads).add_attribute_float("value", case.value as f32);
    }
    test.add_output::<T>(case.out, &typed::<T>(case.y));
    match failure {
        Some(message) => test.run_expect_failure(message),
        None => test.run(),
    }
}

/// The original's `RunAllOpsetAllDomainPadTests` for one type.
fn run_all_of<T: Num>(mode: &str, case: &Case<'_>, failure: Option<&str>) {
    if matches!(T::DATA_TYPE, DataType::F32 | DataType::F64) {
        run_opset::<T>(10, mode, case, failure);
    }
    run_opset::<T>(11, mode, case, failure);
    run_opset::<T>(13, mode, case, failure);
}

/// Under Miri, every this many types of `PadTypes` run a case: float alone, the type of every mode's kernel.
const TYPES_MIRI_STRIDE: usize = 8;

/// The types of the original's `PadTypes`.
const PAD_TYPES: usize = 8;

/// The original's typed test: `run_all_of` for each type of its `PadTypes`.
fn run_all(mode: &str, case: &Case<'_>, failure: Option<&str>) {
    let mut types = Sample::new(TYPES_MIRI_STRIDE);
    if types.next() {
        run_all_of::<f32>(mode, case, failure);
    }
    if types.next() {
        run_all_of::<f64>(mode, case, failure);
    }
    if types.next() {
        run_all_of::<i8>(mode, case, failure);
    }
    if types.next() {
        run_all_of::<i32>(mode, case, failure);
    }
    if types.next() {
        run_all_of::<i64>(mode, case, failure);
    }
    if types.next() {
        run_all_of::<u8>(mode, case, failure);
    }
    if types.next() {
        run_all_of::<u32>(mode, case, failure);
    }
    if types.next() {
        run_all_of::<u64>(mode, case, failure);
    }
    assert_eq!(types.offered(), PAD_TYPES);
}

/// `run_opset` at opset 19 for each type of `PadTypes` (the original's wrap tests).
fn run_19(mode: &str, case: &Case<'_>) {
    let mut types = Sample::new(TYPES_MIRI_STRIDE);
    if types.next() {
        run_opset::<f32>(19, mode, case, None);
    }
    if types.next() {
        run_opset::<f64>(19, mode, case, None);
    }
    if types.next() {
        run_opset::<i8>(19, mode, case, None);
    }
    if types.next() {
        run_opset::<i32>(19, mode, case, None);
    }
    if types.next() {
        run_opset::<i64>(19, mode, case, None);
    }
    if types.next() {
        run_opset::<u8>(19, mode, case, None);
    }
    if types.next() {
        run_opset::<u32>(19, mode, case, None);
    }
    if types.next() {
        run_opset::<u64>(19, mode, case, None);
    }
    assert_eq!(types.offered(), PAD_TYPES);
}

fn ok(mode: &str, case: Case<'_>) {
    run_all(mode, &case, None);
}

const SIX: [f64; 6] = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0];

/// 1 to 30, the input of the 3D tests.
fn thirty() -> Vec<f64> {
    (1..=30).map(f64::from).collect()
}

/// The rows of five values of the 3D input (0 to 5) at `indices`, in their order: the original's expected outputs
/// are made of them.
fn rows(indices: &[usize]) -> Vec<f64> {
    let x = thirty();
    indices.iter().flat_map(|&r| x[r * 5..r * 5 + 5].to_vec()).collect()
}

#[test]
fn pad_spec_example_and_1d() {
    let y = [0.0, 0.0, 1.0, 2.0, 0.0, 0.0, 3.0, 4.0, 0.0, 0.0, 5.0, 6.0];
    ok(
        "constant",
        Case { dims: &[3, 2], x: &SIX, pads: &[0, 2, 0, 0], value: 0.0, out: &[3, 4], y: &y },
    );
    let y = [123.0, 1.0, 2.0, 123.0, 123.0];
    ok(
        "constant",
        Case { dims: &[2], x: &[1.0, 2.0], pads: &[1, 2], value: 123.0, out: &[5], y: &y },
    );
    let y = [1.0, 2.0];
    ok(
        "constant",
        Case { dims: &[2], x: &[1.0, 2.0], pads: &[0, 0], value: 123.0, out: &[2], y: &y },
    );
    let y = [2.0, 1.0, 2.0, 1.0, 4.0, 3.0, 4.0, 3.0, 6.0, 5.0, 6.0, 5.0];
    ok(
        "reflect",
        Case { dims: &[3, 2], x: &SIX, pads: &[0, 1, 0, 1], value: 0.0, out: &[3, 4], y: &y },
    );
    run_19(
        "wrap",
        &Case { dims: &[3, 2], x: &SIX, pads: &[0, 1, 0, 1], value: 0.0, out: &[3, 4], y: &y },
    );
    let y = [1.0, 1.0, 1.0, 2.0, 2.0, 3.0, 3.0, 3.0, 4.0, 4.0, 5.0, 5.0, 5.0, 6.0, 6.0];
    ok(
        "edge",
        Case { dims: &[3, 2], x: &SIX, pads: &[0, 2, 0, 1], value: 0.0, out: &[3, 5], y: &y },
    );
}

// The three wrap tests below come with the original's fix between 1.29.0 and 1.31.1 (026 T338): padding wider than
// the axis wraps around it again.

// PadOpTest.Pad_Wrap_PadsGreaterThanExtent_1D
#[test]
fn pad_wrap_pads_greater_than_extent_1d() {
    let y = [2.0, 3.0, 1.0, 2.0, 3.0, 1.0, 2.0, 3.0, 1.0, 2.0, 3.0, 1.0];
    run_19(
        "wrap",
        &Case { dims: &[3], x: &[1.0, 2.0, 3.0], pads: &[5, 4], value: 0.0, out: &[12], y: &y },
    );
}

// PadOpTest.Pad_Wrap_PrePadGreaterThanSlicedExtent
#[test]
fn pad_wrap_pre_pad_greater_than_sliced_extent() {
    let y = [2.0, 1.0, 2.0, 1.0, 2.0, 1.0, 2.0];
    run_19(
        "wrap",
        &Case {
            dims: &[4],
            x: &[1.0, 2.0, 3.0, 4.0],
            pads: &[5, -2],
            value: 0.0,
            out: &[7],
            y: &y,
        },
    );
}

// PadOpTest.Pad_Wrap_PrePadGreaterThanOuterExtent
#[test]
fn pad_wrap_pre_pad_greater_than_outer_extent() {
    let y = [4.0, 5.0, 6.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0];
    run_19(
        "wrap",
        &Case { dims: &[2, 3], x: &SIX, pads: &[3, 0, 0, 0], value: 0.0, out: &[5, 3], y: &y },
    );
}

#[test]
fn pad_constant_2d_3d_and_4d_with_negative_pads() {
    let x = [11.0, 21.0, 12.0, 22.0];
    #[rustfmt::skip]
    let y = [
        123.0, 123.0, 123.0, 123.0, 123.0, 123.0,
        123.0, 123.0, 11.0, 21.0, 123.0, 123.0,
        123.0, 123.0, 12.0, 22.0, 123.0, 123.0,
        123.0, 123.0, 123.0, 123.0, 123.0, 123.0,
    ];
    ok(
        "constant",
        Case { dims: &[2, 2], x: &x, pads: &[1, 2, 1, 2], value: 123.0, out: &[4, 6], y: &y },
    );
    let x = [11.0, 21.0, 31.0, 12.0, 22.0, 32.0];
    #[rustfmt::skip]
    let y = [
        123.0, 123.0, 123.0, 123.0,
        123.0, 123.0, 11.0, 21.0,
        123.0, 123.0, 12.0, 22.0,
        123.0, 123.0, 123.0, 123.0,
    ];
    ok(
        "constant",
        Case { dims: &[2, 3], x: &x, pads: &[1, 2, 1, -1], value: 123.0, out: &[4, 4], y: &y },
    );
    let y = [12.0, 22.0, 32.0];
    ok(
        "constant",
        Case { dims: &[2, 3], x: &x, pads: &[-1, 0, 0, 0], value: 123.0, out: &[1, 3], y: &y },
    );
    let pads = [0, 0, -1, 0, 0, -1];
    ok(
        "constant",
        Case {
            dims: &[1, 1, 3],
            x: &[0.0, 1.0, 2.0],
            pads: &pads,
            value: 0.0,
            out: &[1, 1, 1],
            y: &[1.0],
        },
    );
    let x: Vec<f64> = (0..100).map(f64::from).collect();
    let y: Vec<f64> =
        (0..7).flat_map(|i| (0..3).map(move |j| f64::from(13 + 10 * i + j))).collect();
    let pads = [0, 0, -1, -3, 0, 0, -2, -4];
    ok(
        "constant",
        Case { dims: &[1, 1, 10, 10], x: &x, pads: &pads, value: 0.0, out: &[1, 1, 7, 3], y: &y },
    );
    let x = [11.0, 12.0, 21.0, 22.0, 111.0, 112.0, 121.0, 122.0];
    let y = [0.0, 0.0, 0.0, 0.0, 11.0, 12.0, 21.0, 22.0];
    let pads = [1, 0, 0, -1, 0, 0];
    ok(
        "constant",
        Case { dims: &[2, 2, 2], x: &x, pads: &pads, value: 0.0, out: &[2, 2, 2], y: &y },
    );
}

#[rustfmt::skip]
const EDGE_2D: [f64; 42] = [
    11.0, 11.0, 11.0, 21.0, 31.0, 31.0, 31.0,
    11.0, 11.0, 11.0, 21.0, 31.0, 31.0, 31.0,
    11.0, 11.0, 11.0, 21.0, 31.0, 31.0, 31.0,
    12.0, 12.0, 12.0, 22.0, 32.0, 32.0, 32.0,
    12.0, 12.0, 12.0, 22.0, 32.0, 32.0, 32.0,
    12.0, 12.0, 12.0, 22.0, 32.0, 32.0, 32.0,
];

#[test]
fn pad_edge_reflect_and_wrap_2d_and_3d() {
    let x = [11.0, 21.0, 31.0, 12.0, 22.0, 32.0];
    ok(
        "edge",
        Case { dims: &[2, 3], x: &x, pads: &[2, 2, 2, 2], value: 0.0, out: &[6, 7], y: &EDGE_2D },
    );
    let y = EDGE_2D.repeat(3);
    let pads = [1, 2, 2, 1, 2, 2];
    ok("edge", Case { dims: &[1, 2, 3], x: &x, pads: &pads, value: 0.0, out: &[3, 6, 7], y: &y });
    let x = [11.0, 21.0, 31.0, 12.0, 22.0, 32.0, 13.0, 23.0, 33.0];
    #[rustfmt::skip]
    let y = [
        33.0, 23.0, 13.0, 23.0, 33.0, 23.0, 13.0,
        32.0, 22.0, 12.0, 22.0, 32.0, 22.0, 12.0,
        31.0, 21.0, 11.0, 21.0, 31.0, 21.0, 11.0,
        32.0, 22.0, 12.0, 22.0, 32.0, 22.0, 12.0,
        33.0, 23.0, 13.0, 23.0, 33.0, 23.0, 13.0,
        32.0, 22.0, 12.0, 22.0, 32.0, 22.0, 12.0,
        31.0, 21.0, 11.0, 21.0, 31.0, 21.0, 11.0,
    ];
    ok(
        "reflect",
        Case { dims: &[3, 3], x: &x, pads: &[2, 2, 2, 2], value: 0.0, out: &[7, 7], y: &y },
    );
    #[rustfmt::skip]
    let y = [
        22.0, 32.0, 12.0, 22.0, 32.0, 12.0, 22.0,
        23.0, 33.0, 13.0, 23.0, 33.0, 13.0, 23.0,
        21.0, 31.0, 11.0, 21.0, 31.0, 11.0, 21.0,
        22.0, 32.0, 12.0, 22.0, 32.0, 12.0, 22.0,
        23.0, 33.0, 13.0, 23.0, 33.0, 13.0, 23.0,
        21.0, 31.0, 11.0, 21.0, 31.0, 11.0, 21.0,
        22.0, 32.0, 12.0, 22.0, 32.0, 12.0, 22.0,
    ];
    run_19(
        "wrap",
        &Case { dims: &[3, 3], x: &x, pads: &[2, 2, 2, 2], value: 0.0, out: &[7, 7], y: &y },
    );
}

#[test]
fn pad_3d_inner_no_padding() {
    let x = thirty();
    let pads = [1, 1, 0, 1, 1, 0];
    let mut y = vec![31.0; 20];
    for block in 0..3 {
        y.extend([31.0; 5]);
        y.extend(rows(&[block * 2, block * 2 + 1]));
        y.extend([31.0; 5]);
    }
    y.extend([31.0; 20]);
    ok(
        "constant",
        Case { dims: &[3, 2, 5], x: &x, pads: &pads, value: 31.0, out: &[5, 4, 5], y: &y },
    );
    let y = rows(&[0, 0, 1, 1, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 4, 4, 5, 5]);
    ok("edge", Case { dims: &[3, 2, 5], x: &x, pads: &pads, value: 0.0, out: &[5, 4, 5], y: &y });
    let y = rows(&[3, 2, 3, 2, 1, 0, 1, 0, 3, 2, 3, 2, 5, 4, 5, 4, 3, 2, 3, 2]);
    ok(
        "reflect",
        Case { dims: &[3, 2, 5], x: &x, pads: &pads, value: 0.0, out: &[5, 4, 5], y: &y },
    );
    let y = rows(&[5, 4, 5, 4, 1, 0, 1, 0, 3, 2, 3, 2, 5, 4, 5, 4, 1, 0, 1, 0]);
    run_19(
        "wrap",
        &Case { dims: &[3, 2, 5], x: &x, pads: &pads, value: 0.0, out: &[5, 4, 5], y: &y },
    );
    let y = rows(&[
        4, 5, 4, 5, 4, 5, 0, 1, 0, 1, 0, 1, 2, 3, 2, 3, 2, 3, 4, 5, 4, 5, 4, 5, 0, 1, 0, 1, 0, 1,
    ]);
    let pads = [1, 2, 0, 1, 2, 0];
    run_19(
        "wrap",
        &Case { dims: &[3, 2, 5], x: &x, pads: &pads, value: 0.0, out: &[5, 6, 5], y: &y },
    );
}

#[test]
fn pad_3d_last_pad_and_slice_inner_no_padding() {
    let x = thirty();
    let y = rows(&[1, 1, 1, 1, 3, 3, 5, 5, 5, 5]);
    let pads = [1, -1, 0, 1, 1, 0];
    ok("edge", Case { dims: &[3, 2, 5], x: &x, pads: &pads, value: 0.0, out: &[5, 2, 5], y: &y });
    let y = rows(&[1, 2, 1, 2, 4, 5, 4, 5]);
    let pads = [1, -1, 0, 1, 0, 0];
    ok("edge", Case { dims: &[2, 3, 5], x: &x, pads: &pads, value: 0.0, out: &[4, 2, 5], y: &y });
    let y = rows(&[4, 5, 4, 1, 2, 1, 4, 5, 4, 1, 2, 1]);
    let pads = [1, -1, 0, 1, 1, 0];
    ok(
        "reflect",
        Case { dims: &[2, 3, 5], x: &x, pads: &pads, value: 0.0, out: &[4, 3, 5], y: &y },
    );
    let y = rows(&[4, 5, 1, 2, 4, 5, 1, 2]);
    let pads = [1, -1, 0, 1, 0, 0];
    ok(
        "reflect",
        Case { dims: &[2, 3, 5], x: &x, pads: &pads, value: 0.0, out: &[4, 2, 5], y: &y },
    );
}

#[test]
fn pad_constant_dim_with_zero_input() {
    let c = |dims, pads, out, y| Case { dims, x: &[], pads, value: 1.0, out, y };
    ok("constant", c(&[0], &[1, 1], &[2], &[1.0; 2]));
    ok("constant", c(&[0], &[0, 0], &[0], &[]));
    ok("constant", c(&[0], &[-1, 1], &[0], &[]));
    ok("constant", c(&[2, 0], &[1, 1, 1, 1], &[4, 2], &[1.0; 8]));
    ok("constant", c(&[0, 2], &[1, 1, 1, 1], &[2, 4], &[1.0; 8]));
    ok("constant", c(&[0, 2], &[1, 0, 1, 0], &[2, 2], &[1.0; 4]));
    ok("constant", c(&[2, 0, 2], &[0, 1, 0, 0, 1, 0], &[2, 2, 2], &[1.0; 8]));
}

#[test]
fn pad_edge_and_reflect_dim_with_zero_input() {
    let c = |dims, pads, out| Case { dims, x: &[], pads, value: 1.0, out, y: &[] };
    let edge = "Cannot use 'edge' mode to pad dimension with a value of 0. Input shape:";
    run_all("edge", &c(&[0], &[1, 1], &[0]), Some(&format!("{edge}{{0}}")));
    run_all("edge", &c(&[2, 0], &[1, 1, 1, 1], &[4, 0]), Some(&format!("{edge}{{2,0}}")));
    ok("edge", c(&[2, 0], &[1, 0, 1, 0], &[4, 0]));
    let pads = [0, 1, 1, 0, 1, 1];
    run_all("edge", &c(&[2, 2, 0], &pads, &[2, 4, 0]), Some(&format!("{edge}{{2,2,0}}")));
    ok("edge", c(&[2, 2, 0], &[0, 1, 0, 0, 1, 0], &[2, 4, 0]));
    ok("reflect", c(&[2, 0], &[1, 0, 1, 0], &[4, 0]));
    let reflect =
        "Cannot use 'reflect' mode to pad dimension with a value of 0. Input shape:{0,2,1}";
    run_all("reflect", &c(&[0, 2, 1], &[1, 1, 1, 1, 1, 1], &[0, 4, 2]), Some(reflect));
}

#[test]
fn pad_bool_type() {
    let mut test = OpTester::with_opset("Pad", 13);
    test.add_attribute_string("mode", "constant");
    test.add_input::<bool>(&[3, 2], &[true, false, true, false, true, false]);
    test.add_input::<i64>(&[4], &[0, 2, 0, 0]).add_input::<bool>(&[1], &[true]);
    let row = [true, true, true, false];
    test.add_output::<bool>(&[3, 4], &row.repeat(3)).run();
}

/// Pad at opset 18 in constant mode of ones of dimensions 1, 2, 2, 2 with `pads` and `axes` (of `A`, left out when
/// `None`), as weights of the graph when `initializers`.
fn pad_axes<A: Element>(
    pads: &[i64],
    axes: Option<&[A]>,
    initializers: bool,
    out: &[usize],
    y: &[f64],
) {
    let mut test = OpTester::with_opset("Pad", 18);
    test.add_attribute_string("mode", "constant");
    test.add_input::<f32>(&[1, 2, 2, 2], &[1.0; 8]);
    test.add_input_initializer::<i64>(&[pads.len()], pads, initializers);
    test.add_input_initializer::<f32>(&[1], &[0.0], initializers);
    if let Some(axes) = axes {
        test.add_input_initializer::<A>(&[axes.len()], axes, initializers);
    }
    test.add_output::<f32>(out, &typed::<f32>(y)).run();
}

#[test]
fn pad_constant_axes() {
    let mut test = OpTester::with_opset("Pad", 18);
    test.add_attribute_string("mode", "constant");
    test.add_input::<i32>(&[1, 2, 2, 2], &[1; 8]).add_input::<i64>(&[4], &[0, 1, 0, 1]);
    test.add_input::<i32>(&[1], &[0]).add_input::<i32>(&[2], &[1, 3]);
    test.add_output::<i32>(&[1, 2, 2, 4], &[0, 1, 1, 0].repeat(4)).run();
    let row = [0.0, 1.0, 1.0, 0.0].repeat(4);
    let out = [1, 2, 2, 4];
    pad_axes::<i64>(&[0, 1, 0, 1], Some(&[2, 3]), true, &out, &row);
    let mut y = vec![0.0; 4];
    y.extend([0.0, 1.0, 1.0, 0.0].repeat(2));
    y.extend([0.0; 4]);
    pad_axes::<i64>(&[1, 1, 1, 1], Some(&[2, 3]), true, &[1, 2, 4, 4], &y.repeat(2));
    pad_axes::<i64>(&[0, 0, 0, 1, 0, 0, 0, 1], Some(&[0, 1, 2, 3]), true, &out, &row);
    pad_axes::<i64>(&[0, 0, 0, 1, 0, 0, 0, 1], None, true, &out, &row);
    pad_axes::<i64>(&[1, 0, 1, 0], Some(&[3, 2]), true, &out, &row);
    pad_axes::<i64>(&[1, 1], Some(&[3]), true, &out, &row);
    pad_axes::<i64>(&[1, 1], Some(&[-1]), true, &out, &row);
}

/// Pad at `opset` in `mode` of float `x` of `dims` with `pads` as a weight and the value `value` when given.
fn pad_18(
    opset: i64,
    mode: &str,
    dims: &[usize],
    x: &[f32],
    pads: &[i64],
    value: Option<f32>,
) -> OpTester {
    let mut test = OpTester::with_opset("Pad", opset);
    test.add_attribute_string("mode", mode);
    test.add_input::<f32>(dims, x).add_input_initializer::<i64>(&[pads.len()], pads, true);
    if let Some(value) = value {
        test.add_input_initializer::<f32>(&[], &[value], true);
    }
    test
}

#[test]
fn pad_constant_negative_pads_remove_or_crop_data() {
    let x: Vec<f32> = (1..=16).map(|v| v as f32).collect();
    let mut test = pad_18(18, "constant", &[1, 1, 4, 4], &x, &[0, 0, -4, 0, 0, 0, 4, 0], Some(0.0));
    test.add_output::<f32>(&[1, 1, 4, 4], &[0.0; 16]).run();
    let x: Vec<f32> = (0..144).map(|i| (i % 6 + 1) as f32).collect();
    let mut test =
        pad_18(18, "constant", &[2, 18, 4], &x, &[1, 0x100000, -2, -3, 0, 1], Some(100.0));
    test.add_output::<f32>(&[0, 18 + 0x100000, 3], &[]).run();
    let x: Vec<f32> = (0..48).map(|i| (i % 5 + 1) as f32).collect();
    let mut y = vec![9.0f32; 36];
    #[rustfmt::skip]
    y.extend([3.0, 4.0, 9.0, 2.0, 3.0, 9.0, 1.0, 2.0, 9.0, 5.0, 1.0, 9.0, 4.0, 5.0, 9.0, 3.0, 4.0, 9.0]);
    let mut test = pad_18(18, "constant", &[2, 6, 4], &x, &[1, 3, -2, -1, 0, 1], Some(9.0));
    test.add_output::<f32>(&[2, 9, 3], &y).run();
    let x: Vec<f32> = (1..=30).map(|v| v as f32).collect();
    let mut y = vec![9.0f32; 36];
    y.extend([3.0, 4.0, 5.0, 9.0, 8.0, 9.0, 10.0, 9.0, 13.0, 14.0, 15.0, 9.0]);
    let mut test = pad_18(18, "constant", &[2, 3, 5], &x, &[1, 3, -2, -1, 0, 1], Some(9.0));
    test.add_output::<f32>(&[2, 6, 4], &y).run();
}

#[test]
fn pad_edge_with_negative_pads_and_a_flattened_innermost_axis() {
    let x = [1.0, 2.0, 3.0, 4.0];
    let mut test = pad_18(18, "edge", &[4], &x, &[-4, 3], None);
    test.add_output::<f32>(&[3], &[1.0, 2.0, 3.0]).run_expect_failure("");
    let mut test = pad_18(18, "edge", &[4], &[1.0; 4], &[-3, 3], None);
    test.add_output::<f32>(&[4], &[1.0; 4]).run();
    let x: Vec<f32> = (0..48).map(|v| v as f32).collect();
    let y: Vec<f32> = x.chunks(4).flat_map(|r| [r[0], r[1], r[2], r[3], r[3]]).collect();
    let mut test = pad_18(18, "edge", &[2, 3, 2, 4], &x, &[0, 0, 0, 0, 0, 0, 0, 1], None);
    test.add_output::<f32>(&[2, 3, 2, 5], &y).run();
}

#[test]
fn pad_reflect_and_wrap_after_negative_front_pads() {
    let x = [1.0, 2.0, 3.0, 4.0];
    let mut test = pad_18(18, "reflect", &[4], &x, &[-3, 3], None);
    let message = "Pad reflect requires axis length >= 2 after slicing";
    test.add_output::<f32>(&[4], &[2.0, 3.0, 4.0, 1.0]).run_expect_failure(message);
    let mut test = pad_18(19, "wrap", &[4], &x, &[-3, 3], None);
    test.add_output::<f32>(&[4], &[4.0; 4]).run();
}

/// Reflect at opset 18 of `x` of `dims` with `pads`, which fails with `message` (the output does not matter).
fn reflect_fails(dims: &[usize], x: &[f32], pads: &[i64], out: &[usize], message: &str) {
    let mut test = pad_18(18, "reflect", dims, x, pads, None);
    test.add_output::<f32>(out, &vec![0.0; out.iter().product()]).run_expect_failure(message);
}

#[test]
fn pad_reflect_pads_beyond_the_extent() {
    let (three, nine) = ([1.0, 2.0, 3.0], [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0]);
    reflect_fails(&[3], &three, &[10, 0], &[13], "Pad reflect: pre-pad");
    reflect_fails(&[3], &three, &[0, 10], &[13], "Pad reflect: post-pad");
    reflect_fails(&[3], &three, &[5, 5], &[13], "Pad reflect: pre-pad");
    reflect_fails(&[3, 3], &nine, &[5, 0, 0, 0], &[8, 3], "Pad reflect: pre-pad");
    reflect_fails(&[3, 3], &nine, &[0, 0, 0, 5], &[3, 8], "Pad reflect: post-pad");
    let mut test = pad_18(18, "reflect", &[3], &three, &[2, 2], None);
    test.add_output::<f32>(&[7], &[3.0, 2.0, 1.0, 2.0, 3.0, 2.0, 1.0]).run();
    reflect_fails(&[3], &three, &[3, 0], &[6], "Pad reflect: pre-pad");
    reflect_fails(&[4], &[1.0, 2.0, 3.0, 4.0], &[-2, 4], &[6], "Pad reflect: post-pad");
}

// Every kernel of the operator in import/runtime-ops.tsv (2 to 10, 11 to 12, 13 to 17, 18, 19 to 20, 21 to 22, 23,
// 24 and from 25) at its first and last opset (7 at least, the first the executor loads), for each element type of
// its registration.

fn sweep<T: Num>(opsets: &[i64], cases: &mut Sample) {
    let (x, y) = ([1.0, 2.0, 3.0, 4.0], [9.0, 1.0, 2.0, 9.0, 3.0, 4.0]);
    let case = Case { dims: &[2, 2], x: &x, pads: &[0, 1, 0, 0], value: 9.0, out: &[2, 3], y: &y };
    for &opset in opsets.iter().filter(|_| cases.next()) {
        run_opset::<T>(opset, "constant", &case, None);
    }
}

/// Under Miri, every this many kernels of the sweep run.
const SWEEP_MIRI_STRIDE: usize = 23;

#[test]
fn every_kernel_runs_at_the_first_and_last_opset_of_its_range_for_each_type() {
    let dynamic = [11, 12, 13, 17, 18, 19, 20, 21, 22, 23, 24, 25, LATEST_OPSET];
    let mut cases = Sample::new(SWEEP_MIRI_STRIDE);
    sweep::<f32>(&[7, 10], &mut cases);
    sweep::<f64>(&[7, 10], &mut cases);
    sweep::<f32>(&dynamic, &mut cases);
    sweep::<f64>(&dynamic, &mut cases);
    sweep::<i8>(&dynamic, &mut cases);
    sweep::<i32>(&dynamic, &mut cases);
    sweep::<i64>(&dynamic, &mut cases);
    sweep::<u8>(&dynamic, &mut cases);
    sweep::<u32>(&dynamic, &mut cases);
    sweep::<u64>(&dynamic, &mut cases);
    for opset in dynamic[2..].iter().filter(|_| cases.next()) {
        let mut test = OpTester::with_opset("Pad", *opset);
        test.add_input::<bool>(&[2], &[true, true]).add_input::<i64>(&[2], &[1, 0]);
        test.add_input::<bool>(&[], &[false]).add_output::<bool>(&[3], &[false, true, true]).run();
    }
    assert_eq!(cases.offered(), 2 * 2 + 8 * dynamic.len() + dynamic.len() - 2);
}
