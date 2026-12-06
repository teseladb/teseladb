// Origin: 72ab60f9694c49c22eb686d7c826e211a1689109e0dba383c59ecffd9a330b0e
//! The original's cases of Cast and the quantized Softmax, generated from its test file by the lane's translator.

use super::*;
use crate::tensor::DataType;

/// The original's `TestQuantizeLinearScalarOpset10`.
#[test]
fn quantize_linear_scalar_opset10() {
    {
        let opset = 10;
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[2, -1, 6, 3]));
        b.feed_range(input0_arg, &[2, 4, 6, 3], 0.0, 1.0);
        let input1_arg = b.input(DataType::F32, Some(&[]));
        b.feed_values(input1_arg, &[], &[2.3]);
        let input2_arg = b.input(DataType::U8, Some(&[]));
        b.feed_values(input2_arg, &[], &[10.0]);
        let transpose_1_out_0 = b.intermediate();
        let quantizelinear_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        b.node(
            "QuantizeLinear",
            &[transpose_1_out_0, input1_arg, input2_arg],
            &[quantizelinear_1_out_0],
        );
        let transpose_2 = b.node("Transpose", &[quantizelinear_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 2, 3, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestCast`.
#[test]
fn cast() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::I32, Some(&[-1, 4, -1, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], -1.0, 5.0);
        let transpose_1_out_0 = b.intermediate();
        let cast_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        let cast_1 = b.node("Cast", &[transpose_1_out_0], &[cast_1_out_0]);
        b.int(cast_1, "to", 1);
        let transpose_2 = b.node("Transpose", &[cast_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 2, 3, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestQLinearSoftmax`.
#[test]
fn q_linear_softmax() {
    for opset in [13, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::U8, None);
        b.feed_range(input0_arg, &[1, 384, 384, 21], 0.0, 255.0);
        let transpose_1_out_0 = b.intermediate();
        let input_x_scale = b.init_f32(&[], &[0.50863546]);
        let input_x_zero_point = b.init_u8(&[], &[74]);
        let input_y_scale = b.init_f32(&[], &[0.003921569]);
        let input_y_zero_point = b.init_u8(&[], &[0]);
        let qlinearsoftmax_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        let qlinearsoftmax_1 = b.node_in(
            CONTRIB,
            "QLinearSoftmax",
            &[
                transpose_1_out_0,
                input_x_scale,
                input_x_zero_point,
                input_y_scale,
                input_y_zero_point,
            ],
            &[qlinearsoftmax_1_out_0],
        );
        b.int(qlinearsoftmax_1, "axis", 1);
        b.int(qlinearsoftmax_1, "opset", 13);
        let transpose_2 = b.node("Transpose", &[qlinearsoftmax_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 2, 3, 1]);
        b.tolerance(0.0, 0.0);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `PerAxisQAxisExceedsTransposePermNoOpt`: a QuantizeLinear of axis 4 after a Transpose of perm
/// `[1, 0]` whose output is declared of rank 5; the optimizer leaves the Transpose before the Q.
#[test]
fn per_axis_q_axis_exceeds_transpose_perm_no_opt() {
    let mut b = TestBuilder::new(18);
    let input = b.input(DataType::F32, None);
    b.feed_range(input, &[1, 1], 0.0, 1.0);
    let identity_out = b.intermediate();
    let transpose_out = b.intermediate();
    b.b.graph.values[transpose_out as usize].ty = Some(ValueType {
        dtype: DataType::F32,
        shape: Some(SymbolicShape::new(vec![Dim::Unknown; 5]).expect("a shape")),
    });
    let output = b.output();
    let dq_input = b.input(DataType::U8, Some(&[1]));
    b.feed_values(dq_input, &[1], &[1.0]);
    let dq_output = b.output();
    b.node("Identity", &[input], &[identity_out]);
    let transpose = b.node("Transpose", &[identity_out], &[transpose_out]);
    b.ints(transpose, "perm", &[1, 0]);
    let q_scale = b.init_f32(&[3], &[0.05; 3]);
    let q_zero_point = b.init_u8(&[3], &[0; 3]);
    let quantize = b.node("QuantizeLinear", &[transpose_out, q_scale, q_zero_point], &[output]);
    b.int(quantize, "axis", 4);
    let dq_scale = b.init_f32(&[], &[0.05]);
    let dq_zero_point = b.init_u8(&[], &[0]);
    b.node("DequantizeLinear", &[dq_input, dq_scale, dq_zero_point], &[dq_output]);
    check(b, |g| {
        assert_eq!(count(g, "Transpose"), 1);
        assert_eq!(count(g, "QuantizeLinear"), 1);
        assert_eq!(count(g, "DequantizeLinear"), 1);
        let q = g.nodes.iter().find(|n| n.op_type == "QuantizeLinear").expect("the Q");
        let producer = g.nodes.iter().find(|n| n.outputs.contains(&q.inputs[0]));
        assert_eq!(producer.map(|n| n.op_type.as_str()), Some("Transpose"));
    });
}
