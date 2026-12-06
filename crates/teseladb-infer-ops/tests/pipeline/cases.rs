//! The original's cases of the optimizers that only pass with the whole pipeline (026 T295, FR-126), each through the
//! pipeline's levels up to the one the original's session runs, its optimized graph checked as the original checks it
//! and its outputs compared with those of the graph as built.

use teseladb_infer::model::{AttrValue, Graph};
use teseladb_infer::optimize::pipeline::TransformerLevel;
use teseladb_infer::tensor::DataType;

use super::builder::{CONTRIB, DQ, GraphBuilder, Q, Tester, count, op_types_in_order, sweep};

const U8: DataType = DataType::U8;
const F32: DataType = DataType::F32;

/// The name of a quantize or dequantize operator, with its domain when `contrib`, as the original's `QDQOpKeys`.
fn key(op: &str, contrib: bool) -> String {
    if contrib { format!("{CONTRIB}.{op}") } else { op.to_string() }
}

/// DQ, a Transpose of perm 0 2 1, a Softmax over its last axis and the same Transpose: the graph of the GH11605 cases.
fn gh11605(b: &mut GraphBuilder, contrib: bool) {
    let input = b.input(U8, &[1, 4, 4], 0.0, 255.0);
    let dq_output = b.intermediate();
    b.dq(&input, 0.123, Some((U8, 0.0)), &dq_output, contrib);
    let transpose_output = b.intermediate();
    let t = b.node("Transpose", &[&dq_output], &[&transpose_output]);
    b.attribute(t, "perm", AttrValue::Ints(vec![0, 2, 1]));
    let softmax_output = b.intermediate();
    let s = b.node("Softmax", &[&transpose_output], &[&softmax_output]);
    b.attribute(s, "axis", AttrValue::Int(2));
    let output = b.output();
    let t2 = b.node("Transpose", &[&softmax_output], &[&output]);
    b.attribute(t2, "perm", AttrValue::Ints(vec![0, 2, 1]));
}

// QDQTransformerTests.QDQPropagation_GH11605_Opset12_19: the propagation puts a Q and DQ pair after the first
// Transpose, the transpose optimizer moves it down to the Softmax and mends the node units, and level 2 runs the
// Transpose on the 8-bit data.
#[test]
fn qdq_propagation_gh11605_opset12_19() {
    for contrib in [false, true] {
        let check = |g: &Graph| {
            let expected =
                ["Transpose".to_string(), key(DQ, contrib), "Softmax".into(), "Transpose".into()];
            assert_eq!(op_types_in_order(g, true), expected, "contrib {contrib}");
            let first = g.nodes.iter().find(|n| n.op_type == "Transpose").expect("the Transpose");
            let input = first.inputs[0].and_then(|v| g.value(v)).and_then(|v| v.ty.as_ref());
            assert_eq!(input.map(|t| t.dtype), Some(U8));
        };
        Tester::new(12, TransformerLevel::Level2).run(|b| gh11605(b, contrib), check);
    }
}

// QDQTransformerTests.QDQPropagation_GH11605_Opset13: the second Transpose flips before the DQ and both cancel.
#[test]
fn qdq_propagation_gh11605_opset13() {
    for contrib in [false, true] {
        for opset in [13, 19] {
            let check = |g: &Graph| {
                let expected = [key(DQ, contrib), "Softmax".to_string()];
                assert_eq!(op_types_in_order(g, true), expected, "contrib {contrib} opset {opset}");
            };
            Tester::new(opset, TransformerLevel::Level2).run(|b| gh11605(b, contrib), check);
        }
    }
}

/// The domain of the quantize and dequantize nodes a case builds.
fn qdq_domain(contrib: bool) -> &'static str {
    if contrib { CONTRIB } else { "" }
}

/// The Q and DQ nodes of the case's domain.
fn q_and_dq(g: &Graph, contrib: bool) -> (usize, usize) {
    (count(g, qdq_domain(contrib), Q), count(g, qdq_domain(contrib), DQ))
}

/// The DQ nodes of both domains.
fn all_dq(g: &Graph) -> usize {
    count(g, "", DQ) + count(g, CONTRIB, DQ)
}

fn conv_attributes(
    b: &mut GraphBuilder,
    conv: usize,
    kernel: i64,
    stride: i64,
    group: i64,
    pad: i64,
) {
    b.attribute(conv, "dilations", AttrValue::Ints(vec![1, 1]));
    b.attribute(conv, "kernel_shape", AttrValue::Ints(vec![kernel, kernel]));
    b.attribute(conv, "strides", AttrValue::Ints(vec![stride, stride]));
    b.attribute(conv, "group", AttrValue::Int(group));
    b.attribute(conv, "pads", AttrValue::Ints(vec![pad; 4]));
}

/// The original's WeightBiasQuantization testers: level 1 as the baseline, level 2 as the target, opsets 18 and 19,
/// with and without the contributed Q and DQ.
fn weight_bias_tester(build: impl Fn(&mut GraphBuilder, bool), check: impl Fn(&Graph, bool)) {
    for contrib in [false, true] {
        for opset in [18, 19] {
            Tester::new(opset, TransformerLevel::Level2)
                .baseline(TransformerLevel::Level1)
                .run(|b| build(b, contrib), |g| check(g, contrib));
        }
    }
}

/// No Q or DQ left and one `op` of `domain`.
fn fully_quantized(op: &'static str, domain: &'static str) -> impl Fn(&Graph, bool) {
    move |g, contrib| {
        assert_eq!(
            q_and_dq(g, contrib),
            (0, 0),
            "contrib {contrib}: {:?}",
            op_types_in_order(g, true)
        );
        assert_eq!(count(g, domain, op), 1);
    }
}

// QDQTransformerTests.WeightBiasQuantization_Conv_Bias: the float bias is quantized, then the Conv becomes a
// QLinearConv.
#[test]
fn weight_bias_quantization_conv_bias() {
    let build = |b: &mut GraphBuilder, contrib: bool| {
        let input = b.input(U8, &[1, 24, 128, 128], 0.0, 255.0);
        let weight = b.initializer(U8, &[24, 1, 3, 3], &sweep(216, 0.0, 255.0));
        let bias = b.initializer(F32, &[24], &sweep(24, -0.1, 0.1));
        let (input_dq, weight_dq, conv_out, output) =
            (b.intermediate(), b.intermediate(), b.intermediate(), b.output());
        b.dq(&input, 0.07, Some((U8, 0.0)), &input_dq, contrib);
        b.dq_per_axis(&weight, &[0.05; 24], (U8, &[0.0; 24]), 0, &weight_dq, contrib);
        let conv = b.node("Conv", &[&input_dq, &weight_dq, &bias], &[&conv_out]);
        conv_attributes(b, conv, 3, 1, 24, 1);
        b.q(&conv_out, 0.14, Some((U8, 127.0)), &output, contrib);
    };
    weight_bias_tester(build, fully_quantized("QLinearConv", ""));
}

// QDQTransformerTests.WeightBiasQuantization_Conv_Weight_Bias: the float weight and bias are quantized.
#[test]
fn weight_bias_quantization_conv_weight_bias() {
    let build = |b: &mut GraphBuilder, contrib: bool| {
        let input = b.input(U8, &[1, 24, 67, 67], 0.0, 255.0);
        let weight = b.initializer(F32, &[24, 1, 5, 5], &sweep(600, -0.1, 0.1));
        let bias = b.initializer(F32, &[24], &sweep(24, -0.1, 0.1));
        let (input_dq, conv_out, output) = (b.intermediate(), b.intermediate(), b.output());
        b.dq(&input, 0.014, Some((U8, 127.0)), &input_dq, contrib);
        let conv = b.node("Conv", &[&input_dq, &weight, &bias], &[&conv_out]);
        conv_attributes(b, conv, 5, 2, 24, 0);
        b.q(&conv_out, 0.014, Some((U8, 127.0)), &output, contrib);
    };
    weight_bias_tester(build, fully_quantized("QLinearConv", ""));
}

// QDQTransformerTests.WeightBiasQuantization_ConvTranspose_Weight: the weight is quantized; with no 8-bit
// ConvTranspose kernel the nodes stay.
#[test]
fn weight_bias_quantization_conv_transpose_weight() {
    let build = |b: &mut GraphBuilder, contrib: bool| {
        let input = b.input(U8, &[1, 3, 4, 4], 0.0, 255.0);
        let weight = b.initializer(F32, &[3, 3, 3, 3], &sweep(81, -0.1, 0.1));
        let (input_dq, conv_out, output) = (b.intermediate(), b.intermediate(), b.output());
        b.dq(&input, 0.014, Some((U8, 127.0)), &input_dq, contrib);
        let conv = b.node("ConvTranspose", &[&input_dq, &weight], &[&conv_out]);
        conv_attributes(b, conv, 3, 1, 1, 0);
        b.q(&conv_out, 0.014, Some((U8, 127.0)), &output, contrib);
    };
    let check = |g: &Graph, contrib: bool| {
        assert_eq!(q_and_dq(g, contrib).0, 1);
        assert_eq!(all_dq(g), 2);
        assert_eq!(count(g, "", "ConvTranspose"), 1);
    };
    weight_bias_tester(build, check);
}

// QDQTransformerTests.WeightBiasQuantization_ConvTransposePerChannelWeight: the bias is quantized.
#[test]
fn weight_bias_quantization_conv_transpose_per_channel_weight() {
    let build = |b: &mut GraphBuilder, contrib: bool| {
        let input = b.input(U8, &[1, 3, 4, 4], 0.0, 255.0);
        let input_dq = b.intermediate();
        let weight = b.initializer(U8, &[3, 3, 3, 3], &sweep(81, 0.0, 255.0));
        let weight_dq = b.intermediate();
        let bias = b.initializer(F32, &[3], &sweep(3, -0.1, 0.1));
        let (conv_out, output) = (b.intermediate(), b.output());
        b.dq(&input, 0.014, Some((U8, 127.0)), &input_dq, contrib);
        b.dq_per_axis(&weight, &[0.05; 3], (U8, &[0.0; 3]), 1, &weight_dq, contrib);
        let conv = b.node("ConvTranspose", &[&input_dq, &weight_dq, &bias], &[&conv_out]);
        conv_attributes(b, conv, 3, 1, 1, 0);
        b.q(&conv_out, 0.014, Some((U8, 127.0)), &output, contrib);
    };
    let check = |g: &Graph, contrib: bool| {
        assert_eq!(q_and_dq(g, contrib).0, 1);
        assert_eq!(all_dq(g), 3);
        assert_eq!(count(g, "", "ConvTranspose"), 1);
    };
    weight_bias_tester(build, check);
}

/// A Q and DQ pair of `scale` and the u8 `zero_point` after `input`; the DQ's output.
fn qdq_pair(
    b: &mut GraphBuilder,
    input: &str,
    scale: f64,
    zero_point: f64,
    contrib: bool,
) -> String {
    let (q_out, dq_out) = (b.intermediate(), b.intermediate());
    b.q(input, scale, Some((U8, zero_point)), &q_out, contrib);
    b.dq(&q_out, scale, Some((U8, zero_point)), &dq_out, contrib);
    dq_out
}

// QDQTransformerTests.ConvRelu, the cases of an output zero point that is not zero: the Relu cannot go into the
// QLinearConv, so the Conv and its Relu become a FusedConv between its Q and DQ nodes.
#[test]
fn conv_relu_with_a_zero_point_that_is_not_zero() {
    let cases: [(&[usize], &[usize], bool); 4] = [
        (&[1, 12, 37], &[32, 12, 5], false),
        (&[1, 12, 37], &[32, 12, 5], true),
        (&[1, 23, 13, 13], &[30, 23, 3, 3], false),
        (&[1, 22, 11, 13, 15], &[30, 22, 5, 3, 3], false),
    ];
    for (input_shape, weights_shape, contrib) in cases {
        let build = |b: &mut GraphBuilder| {
            let input = b.input(F32, input_shape, -1.0, 1.0);
            let output = b.output();
            let n: usize = weights_shape.iter().product();
            let weight = b.initializer(U8, weights_shape, &sweep(n, 0.0, 255.0));
            let (dq_w, conv_out, relu_out) = (b.intermediate(), b.intermediate(), b.intermediate());
            let dq_conv = qdq_pair(b, &input, 0.004, 129.0, contrib);
            b.dq(&weight, 0.003, Some((U8, 118.0)), &dq_w, contrib);
            b.node("Conv", &[&dq_conv, &dq_w], &[&conv_out]);
            b.node("Relu", &[&conv_out], &[&relu_out]);
            b.q(&relu_out, 0.0039, Some((U8, 1.0)), &output, contrib);
        };
        let check = |g: &Graph| {
            let ops = op_types_in_order(g, true);
            assert_eq!(count(g, "", "QLinearConv"), 0, "{ops:?}");
            assert_eq!((count(g, "", "Conv"), count(g, "", "Relu")), (0, 0), "{ops:?}");
            assert_eq!(count(g, CONTRIB, "FusedConv"), 1, "{ops:?}");
            assert_eq!(q_and_dq(g, contrib), (2, 2), "{ops:?}");
        };
        Tester::new(12, TransformerLevel::Level2)
            .baseline(TransformerLevel::Level1)
            .run(build, check);
    }
}

// QDQTransformerTests.QDQPropagation_Per_Layer_No_Propagation, with the transpose optimizer: the DQ of per-channel
// scales does not propagate past the Transpose, and the optimizer's mending of the node units puts the Transpose in
// a Q and DQ pair whose axis follows the permutation (1 to 3).
#[test]
fn qdq_propagation_per_layer_no_propagation_with_the_transpose_optimizer() {
    for contrib in [false, true] {
        for opset in [12, 18, 19] {
            let build = |b: &mut GraphBuilder| {
                let input = b.input(U8, &[1, 13, 13, 23], 0.0, 255.0);
                let output = b.output();
                let dq_out = b.intermediate();
                let scale = b.initializer(F32, &[13], &[0.0035; 13]);
                let zp = b.initializer(U8, &[13], &[135.0; 13]);
                b.node_in(qdq_domain(contrib), DQ, &[&input, &scale, &zp], &[&dq_out]);
                let t = b.node("Transpose", &[&dq_out], &[&output]);
                b.attribute(t, "perm", AttrValue::Ints(vec![0, 2, 3, 1]));
            };
            let check = |g: &Graph| {
                let expected =
                    [key(DQ, contrib), "Transpose".into(), key(Q, contrib), key(DQ, contrib)];
                assert_eq!(op_types_in_order(g, true), expected, "contrib {contrib} opset {opset}");
                let trailing: Vec<_> = g
                    .nodes
                    .iter()
                    .filter(|n| n.inputs.iter().flatten().all(|v| !g.inputs.contains(v)))
                    .filter(|n| n.op_type == Q || n.op_type == DQ)
                    .map(|n| n.attribute("axis").and_then(|a| a.as_int()))
                    .collect();
                assert_eq!(trailing, [Some(3), Some(3)]);
            };
            Tester::new(opset, TransformerLevel::Level2)
                .baseline(TransformerLevel::Level1)
                .run(build, check);
        }
    }
}

// QDQTransformerTests.DoubleQDQ_Without_Last_Node_Being_Output: Q, DQ, Q and DQ of the same type, scale and zero
// point, one of the four values a graph output; the DQ and Q in the middle go (EnsureUniqueDQForNodeUnit copies a DQ
// that is also an output first), to level 1.
#[test]
fn double_qdq_without_last_node_being_output() {
    const U16: DataType = DataType::U16;
    const I16: DataType = DataType::I16;
    // (output index, Q left, DQ left, type, contrib, opset)
    let cases: [(usize, usize, usize, DataType, bool, i64); 18] = [
        (0, 1, 1, U8, false, 12),
        (0, 1, 1, U8, true, 12),
        (0, 1, 1, U16, true, 12),
        (0, 1, 1, I16, true, 12),
        (1, 1, 2, U8, false, 12),
        (1, 1, 2, U8, true, 12),
        (1, 1, 2, U16, true, 12),
        (1, 1, 2, I16, true, 12),
        (1, 1, 2, U16, false, 21),
        (1, 1, 2, I16, false, 21),
        (2, 2, 2, U8, false, 12),
        (2, 2, 2, U8, true, 12),
        (2, 2, 2, U16, true, 12),
        (2, 2, 2, U16, false, 21),
        (3, 1, 1, U8, false, 12),
        (3, 1, 1, U8, true, 12),
        (3, 1, 1, U16, true, 12),
        (3, 1, 1, U16, false, 21),
    ];
    for (output_index, q_count, dq_count, dtype, contrib, opset) in cases {
        // (max - min) / 2 of the type, in its integer arithmetic.
        let zp = match dtype {
            DataType::U8 => 127.0,
            _ => 32767.0,
        };
        let build = |b: &mut GraphBuilder| {
            let input = b.input(F32, &[2, 3, 4], f64::from(f32::MIN_POSITIVE), f64::from(f32::MAX));
            let outputs: Vec<String> = (0..4)
                .map(|i| if i == output_index { b.output() } else { b.intermediate() })
                .collect();
            b.q(&input, 0.003, Some((dtype, zp)), &outputs[0], contrib);
            b.dq(&outputs[0], 0.003, Some((dtype, zp)), &outputs[1], contrib);
            b.q(&outputs[1], 0.003, Some((dtype, zp)), &outputs[2], contrib);
            b.dq(&outputs[2], 0.003, Some((dtype, zp)), &outputs[3], contrib);
        };
        let check = |g: &Graph| {
            let case = format!("output {output_index} {dtype} contrib {contrib} opset {opset}");
            assert_eq!(q_and_dq(g, contrib), (q_count, dq_count), "{case}");
        };
        Tester::new(opset, TransformerLevel::Level1).run(build, check);
    }
}

// QDQTransformerTests.WeightBiasQuantization_Gemm_Weight: the float weight is quantized, then the Gemm becomes a QGemm.
#[test]
fn weight_bias_quantization_gemm_weight() {
    let build = |b: &mut GraphBuilder, contrib: bool| {
        let input = b.input(U8, &[1, 32], 0.0, 255.0);
        let weight = b.initializer(F32, &[32, 16], &sweep(512, -0.1, 0.1));
        let (input_dq, gemm_out, output) = (b.intermediate(), b.intermediate(), b.output());
        b.dq(&input, 0.001, Some((U8, 127.0)), &input_dq, contrib);
        b.node("Gemm", &[&input_dq, &weight], &[&gemm_out]);
        b.q(&gemm_out, 0.144, Some((U8, 127.0)), &output, contrib);
    };
    weight_bias_tester(build, fully_quantized("QGemm", CONTRIB));
}

// QDQTransformerTests.WeightBiasQuantization_Gemm_Weight_Bias: weight (transposed) and bias are quantized.
#[test]
fn weight_bias_quantization_gemm_weight_bias() {
    let build = |b: &mut GraphBuilder, contrib: bool| {
        let input = b.input(U8, &[1, 32], 0.0, 255.0);
        let weight = b.initializer(F32, &[16, 32], &sweep(512, -0.1, 0.1));
        let bias = b.initializer(F32, &[16], &sweep(16, -0.1, 0.1));
        let (input_dq, gemm_out, output) = (b.intermediate(), b.intermediate(), b.output());
        b.dq(&input, 0.001, Some((U8, 127.0)), &input_dq, contrib);
        let gemm = b.node("Gemm", &[&input_dq, &weight, &bias], &[&gemm_out]);
        b.attribute(gemm, "transB", AttrValue::Int(1));
        b.q(&gemm_out, 0.144, Some((U8, 127.0)), &output, contrib);
    };
    weight_bias_tester(build, fully_quantized("QGemm", CONTRIB));
}
