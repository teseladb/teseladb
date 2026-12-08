// Origin: 2dc093b5759da5d6a32aa398cb12e8ada8c855c29f2e51a76c2e12adb147fb86
//! The original's tests of `WeightBiasQuantization` that run the transformer alone. Its case of a Gemm bias that runs
//! level 2 is in `fused_weights.rs`; its cases whose weight or bias the folding of constants turns into constants
//! (`Conv_Bias`, `Conv_Weight_Bias`, `Gemm_Weight`, `Gemm_Weight_Bias` and the two ConvTranspose cases) run with the
//! pipeline (T295).

use super::{CONTRIB, QdqBuilder, count, count_in, run};
use crate::model::{AttrValue, Graph};
use crate::optimize::node_unit::{DQ_OP_NAME, Q_OP_NAME};
use crate::optimize::qdq::{EnsureUniqueDqForNodeUnit, WeightBiasQuantization};
use crate::tensor::DataType;

const U8: DataType = DataType::U8;

/// `n` values from `lo` to `hi`, in place of the original's random values of that range.
fn sweep(n: usize, lo: f64, hi: f64) -> Vec<f64> {
    let last = (n.max(2) - 1) as f64;
    (0..n).map(|i| lo + (hi - lo) * i as f64 / last).collect()
}

/// The transformer alone, as the original's tester registers it, after the unique DQ nodes its session ensures.
fn transform(t: QdqBuilder) -> Graph {
    let (mut g, mut w) = t.build();
    run(&[&EnsureUniqueDqForNodeUnit], &mut g, &mut w);
    run(&[&WeightBiasQuantization], &mut g, &mut w);
    g
}

fn q_and_dq(g: &Graph) -> (usize, usize) {
    (
        count(g, Q_OP_NAME) + count_in(g, CONTRIB, Q_OP_NAME),
        count(g, DQ_OP_NAME) + count_in(g, CONTRIB, DQ_OP_NAME),
    )
}

fn conv_attributes(
    t: &mut QdqBuilder,
    conv: usize,
    kernel: i64,
    stride: i64,
    group: i64,
    pad: i64,
) {
    t.attribute(conv, "dilations", AttrValue::Ints(vec![1, 1]));
    t.attribute(conv, "kernel_shape", AttrValue::Ints(vec![kernel, kernel]));
    t.attribute(conv, "strides", AttrValue::Ints(vec![stride, stride]));
    t.attribute(conv, "group", AttrValue::Int(group));
    t.attribute(conv, "pads", AttrValue::Ints(vec![pad; 4]));
}

#[test]
fn weight_bias_quantization_conv_with_relu() {
    for contrib in [false, true] {
        let mut t = QdqBuilder::new(20, contrib);
        let input = t.input(DataType::F32, &[1, 1, 4, 4]);
        let weight = t.initializer(DataType::F32, &[2, 1, 3, 3], &sweep(18, -1.0, 1.0));
        let input_q = t.intermediate();
        let input_dq = t.intermediate();
        let conv_out = t.intermediate();
        let relu_out = t.intermediate();
        let relu_q = t.intermediate();
        let relu_dq = t.output();
        t.q(&input, 0.18, Some((U8, 127.0)), &input_q);
        t.dq(&input_q, 0.18, Some((U8, 127.0)), &input_dq);
        let conv = t.node("Conv", &[&input_dq, &weight], &[&conv_out]);
        conv_attributes(&mut t, conv, 3, 1, 1, 0);
        t.node("Relu", &[&conv_out], &[&relu_out]);
        t.q(&relu_out, 0.69, Some((U8, 127.0)), &relu_q);
        t.dq(&relu_q, 0.69, Some((U8, 127.0)), &relu_dq);
        let g = transform(t);
        // The weight is quantized: one more Q and DQ pair.
        assert_eq!(q_and_dq(&g), (2 + 1, 2 + 1), "{contrib}");
        assert_eq!(count(&g, "Conv"), 1);
        assert_eq!(count(&g, "Relu"), 1);
    }
}

#[test]
fn weight_bias_quantization_skip_if_output_not_quantized() {
    for add_final_reshape in [false, true] {
        let mut t = QdqBuilder::new(21, false);
        let input = t.input(U8, &[1, 24, 67, 67]);
        let weight = t.initializer(DataType::F32, &[24, 1, 5, 5], &sweep(600, -0.1, 0.1));
        let bias = t.initializer(DataType::F32, &[24], &sweep(24, -0.1, 0.1));
        let input_dq = t.intermediate();
        let conv_out = if add_final_reshape { t.intermediate() } else { t.output() };
        t.dq(&input, 0.014, Some((U8, 127.0)), &input_dq);
        let conv = t.node("Conv", &[&input_dq, &weight, &bias], &[&conv_out]);
        conv_attributes(&mut t, conv, 5, 2, 24, 0);
        if add_final_reshape {
            let output = t.output();
            let shape = t.initializer(DataType::I64, &[2], &[1.0, -1.0]);
            t.node("Reshape", &[&conv_out, &shape], &[&output]);
        }
        let g = transform(t);
        // The graph keeps its nodes.
        assert_eq!(count(&g, DQ_OP_NAME), 1);
        assert_eq!(count(&g, "Conv"), 1);
        assert_eq!(count(&g, Q_OP_NAME), 0);
        assert_eq!(count(&g, "Reshape"), usize::from(add_final_reshape));
    }
}

/// The original's `WeightBiasQuantization_NonNegativeAxisWithUnknownWeightShape`: a per-channel DQ of axis 0 over a
/// weight of no shape; the bias stays as it is and nothing breaks.
#[test]
fn weight_bias_quantization_non_negative_axis_with_unknown_weight_shape() {
    const CHANNELS: usize = 24;
    let mut t = QdqBuilder::new(18, false);
    let input = t.input(U8, &[1, CHANNELS, 8, 8]);
    let weight = t.input(U8, &[1]);
    let weight_id = t.b.graph.value_id(&weight).expect("the weight");
    t.b.graph.values[weight_id as usize].ty =
        Some(crate::model::ValueType { dtype: U8, shape: None });
    let bias = t.initializer(DataType::F32, &[CHANNELS], &sweep(CHANNELS, -0.1, 0.1));
    let input_dq = t.intermediate();
    let weight_dq = t.intermediate();
    let conv_out = t.intermediate();
    let output = t.output();
    t.dq(&input, 0.07, Some((U8, 0.0)), &input_dq);
    let scale = t.initializer(DataType::F32, &[CHANNELS], &[0.05; CHANNELS]);
    let zero_point = t.initializer(U8, &[CHANNELS], &[0.0; CHANNELS]);
    let dq = t.node(DQ_OP_NAME, &[&weight, &scale, &zero_point], &[&weight_dq]);
    t.attribute(dq, "axis", AttrValue::Int(0));
    let conv = t.node("Conv", &[&input_dq, &weight_dq, &bias], &[&conv_out]);
    t.attribute(conv, "kernel_shape", AttrValue::Ints(vec![3, 3]));
    t.attribute(conv, "group", AttrValue::Int(CHANNELS as i64));
    t.attribute(conv, "pads", AttrValue::Ints(vec![1; 4]));
    t.q(&conv_out, 0.14, Some((U8, 127.0)), &output);
    let g = transform(t);
    assert_eq!((count(&g, DQ_OP_NAME), count(&g, Q_OP_NAME), count(&g, "Conv")), (3, 1, 1));
    assert_eq!(count(&g, "QLinearConv"), 0);
}

/// `DQ(input) -> Conv(weight, bias) -> activation -> Q` of a float weight of `values` and an input DQ of the scale
/// `input_scale` (`None`: a scalar); the Q and DQ nodes after the transformer.
fn float_weight(
    values: &[f64],
    activation: Option<&str>,
    input_scale: Option<&[f64]>,
) -> (usize, usize) {
    let mut t = QdqBuilder::new(20, false);
    let input = t.input(U8, &[1, 2, 4, 4]);
    let weight = t.initializer(DataType::F32, &[2, 2, 1, 1], values);
    let (input_dq, conv_out, output) = (t.intermediate(), t.intermediate(), t.output());
    match input_scale {
        None => {
            t.dq(&input, 0.1, Some((U8, 0.0)), &input_dq);
        }
        Some(scales) => {
            let s = t.initializer(DataType::F32, &[scales.len()], scales);
            let z = t.initializer(U8, &[scales.len()], &vec![0.0; scales.len()]);
            let dq = t.node(DQ_OP_NAME, &[&input, &s, &z], &[&input_dq]);
            t.attribute(dq, "axis", AttrValue::Int(1));
        }
    }
    t.node("Conv", &[&input_dq, &weight], &[&conv_out]);
    let q_input = match activation {
        Some(op) => {
            let out = t.intermediate();
            t.node(op, &[&conv_out], &[&out]);
            out
        }
        None => conv_out,
    };
    t.q(&q_input, 0.2, Some((U8, 0.0)), &output);
    q_and_dq(&transform(t))
}

#[test]
fn weight_bias_quantization_of_a_float_weight_through_clip_or_of_zeros() {
    // A weight of zeros has a range of one point: its scale is 1.
    assert_eq!(float_weight(&[0.0; 4], None, None), (2, 2));
    assert_eq!(float_weight(&[0.5, -0.5, 0.25, 1.0], Some("Clip"), None), (2, 2));
    // A Sigmoid between the node and the Q is no path of Relu and Clip nodes.
    assert_eq!(float_weight(&[0.5, -0.5, 0.25, 1.0], Some("Sigmoid"), None), (1, 1));
    // An input quantized per channel has no scale of its own.
    assert_eq!(float_weight(&[0.5, -0.5, 0.25, 1.0], None, Some(&[0.1, 0.2])), (1, 1));
}

/// The scale of a per-channel weight DQ: a weight of the given values, or a graph input of a symbolic or unknown shape.
enum Scale {
    Weight(usize),
    Symbolic,
    Unknown,
}

/// `DQ(input) -> op(DQ(weight), bias of 2) -> Q` with a per-channel weight DQ of `scale` and `axis`; the weight a graph
/// input of no shape when `unknown_weight`. Whether the bias got its DQ node.
fn per_channel(op: &str, scale: Scale, axis: Option<i64>, unknown_weight: bool) -> bool {
    let mut t = QdqBuilder::new(20, false);
    let input = t.input(U8, &[1, 2, 4, 4]);
    let weight = if unknown_weight {
        let w = t.input(U8, &[1]);
        let id = t.b.graph.value_id(&w).expect("the weight");
        t.b.graph.values[id as usize].ty = Some(crate::model::ValueType { dtype: U8, shape: None });
        w
    } else {
        t.initializer(U8, &[2, 2, 1, 1], &[1.0, 2.0, 3.0, 4.0])
    };
    let bias = t.initializer(DataType::F32, &[2], &[0.1, -0.1]);
    let (input_dq, weight_dq, out, output) =
        (t.intermediate(), t.intermediate(), t.intermediate(), t.output());
    t.dq(&input, 0.1, Some((U8, 0.0)), &input_dq);
    let scale = match scale {
        Scale::Weight(n) => t.initializer(DataType::F32, &[n], &vec![0.05; n]),
        Scale::Symbolic | Scale::Unknown => {
            let s = t.input(DataType::F32, &[2]);
            let id = t.b.graph.value_id(&s).expect("the scale");
            let shape = matches!(scale, Scale::Symbolic).then(|| {
                crate::tensor::SymbolicShape::new(vec![crate::tensor::Dim::Param("c".into())])
                    .expect("a shape")
            });
            t.b.graph.values[id as usize].ty =
                Some(crate::model::ValueType { dtype: DataType::F32, shape });
            s
        }
    };
    let dq = t.node(DQ_OP_NAME, &[&weight, &scale], &[&weight_dq]);
    if let Some(axis) = axis {
        t.attribute(dq, "axis", AttrValue::Int(axis));
    }
    t.node(op, &[&input_dq, &weight_dq, &bias], &[&out]);
    t.q(&out, 0.2, Some((U8, 0.0)), &output);
    // The DQ nodes of the input and the weight.
    let before = 2;
    let g = transform(t);
    q_and_dq(&g).1 > before
}

#[test]
fn weight_bias_quantization_per_channel_scales_that_fit() {
    assert!(per_channel("ConvTranspose", Scale::Weight(2), None, false));
    assert!(per_channel("Conv", Scale::Weight(2), Some(0), false));
    assert!(per_channel("Conv", Scale::Weight(2), Some(-4), false));
    assert!(!per_channel("Conv", Scale::Weight(2), None, false));
}

#[test]
fn weight_bias_quantization_per_channel_scales_that_do_not_fit() {
    assert!(!per_channel("Conv", Scale::Weight(4), Some(0), false));
    assert!(!per_channel("Conv", Scale::Symbolic, Some(0), false));
    assert!(!per_channel("Conv", Scale::Unknown, Some(0), false));
    assert!(!per_channel("Conv", Scale::Weight(2), Some(-4), true));
}

#[test]
fn weight_bias_quantization_gemm_handle_negative_dq_axis() {
    for contrib in [false, true] {
        let mut t = QdqBuilder::new(20, contrib);
        let input = t.input(U8, &[2, 16]);
        let weight = t.initializer(U8, &[16, 16], &sweep(256, 0.0, 255.0));
        let bias = t.initializer(DataType::F32, &[16], &sweep(16, -0.1, 0.1));
        let input_dq = t.intermediate();
        let weight_dq = t.intermediate();
        let gemm_out = t.intermediate();
        let output = t.output();
        t.dq(&input, 0.001, Some((U8, 0.0)), &input_dq);
        // A weight quantized per channel, with a negative axis.
        let scales = t.initializer(DataType::F32, &[16], &[f64::from(0.05f32); 16]);
        let zps = t.initializer(U8, &[16], &[0.0; 16]);
        let domain = if contrib { CONTRIB } else { "" };
        let dq = t.node_in(domain, DQ_OP_NAME, &[&weight, &scales, &zps], &[&weight_dq]);
        t.attribute(dq, "axis", AttrValue::Int(-1));
        t.node("Gemm", &[&input_dq, &weight_dq, &bias], &[&gemm_out]);
        t.q(&gemm_out, 0.144, Some((U8, 69.0)), &output);
        let g = transform(t);
        // The bias gets a DQ node.
        assert_eq!(q_and_dq(&g), (1, 2 + 1), "{contrib}");
    }
}
