// Origin: 98bdf68dbbdf2fe1f3f3cbd0f498ab86b5781eae51b725c0e0719416afb891c8
//! The tests of the original for BitCast (026 T243, FR-117, FR-128), translated from its tests on the CPU
//! (`test/providers/cpu/tensor/bitcast_op_test.cc`): those of 16-bit floats (float16 and bfloat16) stay out with their
//! types. The expected values are the input's bytes read as the target type, as the original's `memcpy` makes them.
//! After them, one test runs the kernel of `import/runtime-ops.tsv` for each pair of element types of the same width.

use teseladb_infer::tensor::{DataType, Element};

use crate::tests::support::{LATEST_OPSET, OpTester};

/// The bytes of `input` read as elements of `D`, as the original's `memcpy`.
fn reinterpret<S: Element, D: Element>(input: &[S]) -> Vec<D> {
    let (from, to) = (S::DATA_TYPE.size(), D::DATA_TYPE.size());
    assert_eq!(from, to, "the same width");
    let mut bytes = vec![0u8; from];
    input
        .iter()
        .map(|&x| {
            x.write_le(&mut bytes);
            D::read_le(&bytes)
        })
        .collect()
}

/// The original's `TestBitCastOp`: BitCast at `opset` of `input` of `dims` to `D`.
fn bit_cast_at<S: Element, D: Element>(opset: i64, dims: &[usize], input: &[S]) {
    let expected = reinterpret::<S, D>(input);
    let mut test = OpTester::with_opset("BitCast", opset);
    test.add_attribute_int("to", i64::from(D::DATA_TYPE.format_code()));
    test.add_input::<S>(dims, input).add_output::<D>(dims, &expected);
    test.run();
}

fn bit_cast<S: Element, D: Element>(dims: &[usize], input: &[S]) {
    bit_cast_at::<S, D>(26, dims, input);
}

#[test]
fn float32_and_int32() {
    bit_cast::<f32, i32>(&[4], &[0.0, 1.0, -1.0, 0.5]);
    // 0x3F800000 is 1.0 and 0x40000000 is 2.0.
    bit_cast::<i32, f32>(&[3], &[0, 1_065_353_216, 1_073_741_824]);
    assert_eq!(reinterpret::<i32, f32>(&[1_065_353_216, 1_073_741_824]), [1.0, 2.0]);
}

#[test]
fn double_and_int64() {
    bit_cast::<f64, i64>(&[3], &[0.0, 1.0, -1.0]);
    bit_cast::<i64, f64>(&[2], &[0, 4_607_182_418_800_017_408]);
}

#[test]
fn int8_and_uint8() {
    bit_cast::<i8, u8>(&[5], &[0, 1, -1, 127, -128]);
    bit_cast::<u8, i8>(&[5], &[0, 1, 127, 128, 255]);
}

#[test]
fn float32_to_float32() {
    bit_cast::<f32, f32>(&[3], &[1.0, 2.0, 3.0]);
}

#[test]
fn float32_to_int32_2d_and_3d() {
    let x: Vec<f32> = (1..=12).map(|i| i as f32).collect();
    bit_cast::<f32, i32>(&[2, 3], &x[..6]);
    bit_cast::<f32, i32>(&[2, 2, 3], &x);
}

#[test]
fn empty_and_scalar_tensor() {
    bit_cast::<f32, i32>(&[0], &[]);
    bit_cast::<f32, i32>(&[], &[42.0]);
}

#[test]
fn uint32_to_float32_uint64_to_double_and_int16_to_uint16() {
    bit_cast::<u32, f32>(&[3], &[0, 0x3F80_0000, 0x4000_0000]);
    bit_cast::<u64, f64>(&[2], &[0, 0x3FF0_0000_0000_0000]);
    bit_cast::<i16, u16>(&[5], &[0, 1, -1, 32767, -32768]);
}

// Not in the original's kernel tests: its check of the widths, through the kernel.
#[test]
fn bit_cast_refuses_types_of_different_widths() {
    let mut test = OpTester::with_opset("BitCast", 26);
    test.add_attribute_int("to", i64::from(DataType::I64.format_code()));
    test.add_input::<f32>(&[1], &[1.0]).add_output::<i64>(&[1], &[0]);
    test.run_expect_failure("BitCast requires input and output types to have the same bit-width.");
}

// The kernel of the operator in import/runtime-ops.tsv at its first and last opset, for each pair of its element
// types of the same width (bool is not among them).

fn from<S: Element>(opset: i64, input: &[S]) {
    match S::DATA_TYPE.size() {
        1 => {
            bit_cast_at::<S, i8>(opset, &[2], input);
            bit_cast_at::<S, u8>(opset, &[2], input);
        }
        2 => {
            bit_cast_at::<S, i16>(opset, &[2], input);
            bit_cast_at::<S, u16>(opset, &[2], input);
        }
        4 => {
            bit_cast_at::<S, f32>(opset, &[2], input);
            bit_cast_at::<S, i32>(opset, &[2], input);
            bit_cast_at::<S, u32>(opset, &[2], input);
        }
        _ => {
            bit_cast_at::<S, f64>(opset, &[2], input);
            bit_cast_at::<S, i64>(opset, &[2], input);
            bit_cast_at::<S, u64>(opset, &[2], input);
        }
    }
}

#[test]
fn every_kernel_runs_at_the_first_and_last_opset_of_its_range_for_each_type() {
    for opset in [26, LATEST_OPSET] {
        from::<i8>(opset, &[1, -2]);
        from::<u8>(opset, &[1, 200]);
        from::<i16>(opset, &[1, -2]);
        from::<u16>(opset, &[1, 60_000]);
        from::<f32>(opset, &[1.5, -2.0]);
        from::<i32>(opset, &[1, -2]);
        from::<u32>(opset, &[1, 4_000_000_000]);
        from::<f64>(opset, &[1.5, -2.0]);
        from::<i64>(opset, &[1, -2]);
        from::<u64>(opset, &[1, u64::MAX]);
    }
    let mut test = OpTester::with_opset("BitCast", 26);
    test.add_attribute_int("to", i64::from(DataType::U8.format_code()));
    test.add_input::<bool>(&[1], &[true]).add_output::<u8>(&[1], &[1]);
    test.run_expect_failure("no kernel of ai.onnx BitCast version 26");
}
