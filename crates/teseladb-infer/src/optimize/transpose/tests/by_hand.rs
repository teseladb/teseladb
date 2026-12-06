// Origin: 72ab60f9694c49c22eb686d7c826e211a1689109e0dba383c59ecffd9a330b0e
//! The original's cases that run through a helper of its own or build their graph outside the test model builder,
//! translated by hand.

use super::{CONTRIB, TestBuilder, check, transpose_cost};
use crate::tensor::DataType;

/// The quantization operator of a case.
#[derive(Clone, Copy, PartialEq, Eq)]
enum QuantOp {
    Quantize,
    Dequantize,
}

/// The smallest and largest value of a quantized type.
fn limits(qtype: DataType) -> (f64, f64) {
    match qtype {
        DataType::U8 => (0.0, 255.0),
        DataType::U16 => (0.0, 65535.0),
        DataType::I16 => (-32768.0, 32767.0),
        other => panic!("a quantized type of the cases, not {other}"),
    }
}

/// The original's `RunQuantizeLinearTestCase` and `RunDequantizeLinearTestCase`: Transpose -> (De)QuantizeLinear ->
/// Transpose, where the transposes cancel. `declared` is the declared shape of the scale and zero point: `None` for
/// an unknown rank, -1 for an unknown dimension; `fed` the shape they are fed with: empty for a quantization per
/// tensor (scale 0.05 and the zero point halfway between the limits of the type, rounded towards zero as the
/// original's integer division), else per axis (scales from 0 to 1 and zero points between the limits).
fn quantize_case(
    op: QuantOp,
    qtype: DataType,
    (declared, fed): (Option<&[i64]>, &[usize]),
    axis: Option<i64>,
    contrib: bool,
) {
    let sixteen_bits = matches!(qtype, DataType::U16 | DataType::I16);
    let opsets: &[i64] = if sixteen_bits && !contrib { &[21] } else { &[15, 18, 21] };
    let (qmin, qmax) = limits(qtype);
    for &opset in opsets {
        let mut b = TestBuilder::new(opset);
        let data_type = if op == QuantOp::Quantize { DataType::F32 } else { qtype };
        let input0 = b.input(data_type, Some(&[2, -1, 6, 3]));
        if op == QuantOp::Quantize {
            b.feed_range(input0, &[2, 4, 6, 3], 0.0, 1.0);
        } else {
            b.feed_range(input0, &[2, 4, 6, 3], qmin, qmax);
        }
        let scale = b.input(DataType::F32, declared);
        let zero_point = b.input(qtype, declared);
        if fed.is_empty() {
            b.feed_values(scale, fed, &[0.05]);
            b.feed_values(zero_point, fed, &[((qmax + qmin) / 2.0).trunc()]);
        } else {
            b.feed_range(scale, fed, 0.0, 1.0);
            b.feed_range(zero_point, fed, qmin, qmax);
        }
        let transpose_1_out = b.intermediate();
        let q_out = b.intermediate();
        let transpose_2_out = b.output();
        let transpose_1 = b.node("Transpose", &[input0], &[transpose_1_out]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        let name = if op == QuantOp::Quantize { "QuantizeLinear" } else { "DequantizeLinear" };
        let domain = if contrib { CONTRIB } else { "" };
        let q = b.node_in(domain, name, &[transpose_1_out, scale, zero_point], &[q_out]);
        if let Some(axis) = axis {
            b.int(q, "axis", axis);
        }
        let transpose_2 = b.node("Transpose", &[q_out], &[transpose_2_out]);
        b.ints(transpose_2, "perm", &[0, 2, 3, 1]);
        check(b, |g| assert_eq!(transpose_cost(g), 0));
    }
}

/// The six runs of a case: three element types, in the standard domain and in the original's own.
fn quantize_runs(op: QuantOp, shapes: (Option<&[i64]>, &[usize]), axis: Option<i64>) {
    for contrib in [false, true] {
        for qtype in [DataType::U8, DataType::U16, DataType::I16] {
            quantize_case(op, qtype, shapes, axis, contrib);
        }
    }
}

/// The original's `TestQuantizeLinearScalar`.
#[test]
fn quantize_linear_scalar() {
    quantize_runs(QuantOp::Quantize, (Some(&[]), &[]), None);
}

/// The original's `TestQuantizeLinearScalarIgnoreAxis`: the axis of a quantization per tensor is ignored.
#[test]
fn quantize_linear_scalar_ignore_axis() {
    quantize_runs(QuantOp::Quantize, (Some(&[]), &[]), Some(10));
}

/// The original's `TestQuantizeLinearVector`.
#[test]
fn quantize_linear_vector() {
    quantize_runs(QuantOp::Quantize, (Some(&[-1]), &[2]), Some(0));
}

/// The original's `TestQuantizeLinearVectorUnknownRank`.
#[test]
fn quantize_linear_vector_unknown_rank() {
    quantize_runs(QuantOp::Quantize, (None, &[3]), Some(1));
}

/// The original's `TestDequantizeLinearScalarIgnoreAxis`.
#[test]
fn dequantize_linear_scalar_ignore_axis() {
    quantize_runs(QuantOp::Dequantize, (Some(&[]), &[]), Some(10));
}

/// The original's `TestDequantizeLinearVector`.
#[test]
fn dequantize_linear_vector() {
    quantize_runs(QuantOp::Dequantize, (Some(&[2]), &[2]), Some(-4));
}

/// The original's `TestDequantizeLinearNoAxis`.
#[test]
fn dequantize_linear_no_axis() {
    quantize_runs(QuantOp::Dequantize, (Some(&[]), &[]), None);
}

fn dequantize_no_zero_point(opset: i64) -> TestBuilder {
    let mut b = TestBuilder::new(opset);
    let input0 = b.input(DataType::I8, Some(&[2, -1, 6, 3]));
    b.feed_range(input0, &[2, 4, 6, 3], -128.0, 127.0);
    let scale = b.input(DataType::F32, Some(&[]));
    b.feed_values(scale, &[], &[0.05]);
    let transpose_1_out = b.intermediate();
    let dq_out = b.intermediate();
    let transpose_2_out = b.output();
    let transpose_1 = b.node("Transpose", &[input0], &[transpose_1_out]);
    b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
    b.node("DequantizeLinear", &[transpose_1_out, scale], &[dq_out]);
    let transpose_2 = b.node("Transpose", &[dq_out], &[transpose_2_out]);
    b.ints(transpose_2, "perm", &[0, 2, 3, 1]);
    b
}

/// The original's `TestDequantizeLinearNoZeroPoint`: from opset 21 the QuantizeLinear the optimizer adds names its
/// output type and the transposes cancel; before, the optimizer leaves the graph valid.
#[test]
fn dequantize_linear_no_zero_point() {
    check(dequantize_no_zero_point(21), |g| assert_eq!(transpose_cost(g), 0));
    check(dequantize_no_zero_point(19), |_| {});
}

/// The original's `RegressionTest_Permute1DConstantEmptyPerm`: a transpose of a scalar with an empty `perm` read by
/// a Pad whose pads are an empty weight. The original only initializes its session at level 1.
#[test]
fn regression_permute_1d_constant_empty_perm() {
    let mut b = TestBuilder::new(13);
    b.initialize_only();
    let scalar = b.input(DataType::F32, Some(&[]));
    b.feed_range(scalar, &[], 0.0, 1.0);
    let transpose_out = b.intermediate();
    let transpose = b.node("Transpose", &[scalar], &[transpose_out]);
    b.ints(transpose, "perm", &[]);
    let pads = b.init_i64(&[0], &[]);
    let pad_out = b.output();
    b.node("Pad", &[transpose_out, pads], &[pad_out]);
    check(b, |_| {});
}
