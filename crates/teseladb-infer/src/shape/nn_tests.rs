//! Tests of the inference of the standard family `nn` (026 FR-120) beyond the translated cases: convolutions and
//! poolings with attributes of the wrong size, the normalizations, `Dropout`, `Flatten`, `RotaryEmbedding` and
//! `Attention`, each refusal with the format's message.

use super::tensor_tests::{F32, I64, first, op, param, refusal, some};
use super::tests::OneNode;
use crate::tensor::{DataType, Dim};

const U8: DataType = DataType::U8;
const I8: DataType = DataType::I8;

fn conv() -> OneNode {
    op("Conv").input("x", F32, &[1, 2, 5, 5]).input("w", F32, &[4, 2, 3, 3])
}

fn max_pool() -> OneNode {
    op("MaxPool").input("x", F32, &[1, 2, 5, 5])
}

#[test]
fn conv_and_pool_refuse_attributes_of_the_wrong_size() {
    let msg = |m: &str| format!("[ShapeInferenceError] {m}");
    assert_eq!(refusal(&conv().ints("strides", &[1])), msg("Attribute strides has incorrect size"));
    assert_eq!(
        refusal(&conv().ints("dilations", &[1])),
        msg("Attribute dilations has incorrect size")
    );
    assert_eq!(
        refusal(&conv().ints("kernel_shape", &[3])),
        msg("Attribute kernel_shape has incorrect size")
    );
    assert_eq!(refusal(&conv().ints("pads", &[0, 0])), msg("Attribute pads has incorrect size"));
    assert_eq!(refusal(&max_pool()), msg("Attribute kernel_shape must be specified"));
    let scalar_weight = op("Conv")
        .input("x", F32, &[1, 2, 5, 5])
        .input("w", F32, &[])
        .ints("kernel_shape", &[3, 3]);
    assert_eq!(refusal(&scalar_weight), msg("Second input tensor has wrong dimension"));
}

#[test]
fn ceil_mode_drops_a_window_that_starts_in_the_padding() {
    let node = op("MaxPool")
        .input("x", F32, &[1, 1, 4])
        .ints("kernel_shape", &[1])
        .ints("strides", &[3])
        .ints("pads", &[0, 2])
        .int("ceil_mode", 1);
    assert_eq!(first(&node), some(F32, &[1, 1, 2]));
}

#[test]
fn same_padding_of_a_strided_named_size_leaves_it_unknown() {
    let node = op("Conv")
        .input_dims("x", F32, Some(vec![Dim::Value(1), Dim::Value(2), param("h")]))
        .input("w", F32, &[4, 2, 3])
        .ints("strides", &[2])
        .attr_string("auto_pad", "SAME_UPPER");
    assert_eq!(first(&node), Some((F32, Some(vec![Dim::Value(1), Dim::Value(4), Dim::Unknown]))));
}

#[test]
fn global_pool_of_a_vector_gives_no_shape() {
    assert_eq!(first(&op("GlobalAveragePool").input("x", F32, &[3])), Some((F32, None)));
    assert_eq!(first(&op("GlobalAveragePool").input_dims("x", F32, None)), Some((F32, None)));
}

fn qlinear_conv(x_zero: Option<DataType>, w_zero: Option<DataType>) -> OneNode {
    let node = op("QLinearConv").input("x", U8, &[1, 1, 3, 3]).input("xs", F32, &[]);
    let node = match x_zero {
        Some(t) => node.input("xz", t, &[]),
        None => node.missing(),
    };
    let node = node.input("w", U8, &[1, 1, 1, 1]).input("ws", F32, &[]);
    let node = match w_zero {
        Some(t) => node.input("wz", t, &[]),
        None => node.missing(),
    };
    node.input("ys", F32, &[]).input("yz", U8, &[])
}

#[test]
fn qlinear_conv_needs_zero_points_of_the_types_of_their_tensors() {
    assert_eq!(first(&qlinear_conv(Some(U8), Some(U8))), some(U8, &[1, 1, 3, 3]));
    assert_eq!(
        refusal(&qlinear_conv(Some(I8), Some(U8))),
        "[TypeInferenceError] input and zero_point pair is expected to have be same type in node QLinearConv."
    );
    assert_eq!(
        refusal(&qlinear_conv(None, Some(U8))),
        "[TypeInferenceError] input and zero_point pair is expected to have be same type in node QLinearConv."
    );
    assert_eq!(
        refusal(&qlinear_conv(Some(U8), Some(I8))),
        "[TypeInferenceError] weight and zero_point pair is expected to have same type in node QLinearConv."
    );
}

fn conv_transpose(input: &[usize], weight: Vec<Dim>) -> OneNode {
    op("ConvTranspose").input("x", F32, input).input_dims("w", F32, Some(weight))
}

fn sizes(d: &[usize]) -> Vec<Dim> {
    d.iter().map(|&v| Dim::Value(v)).collect()
}

#[test]
fn conv_transpose_checks_its_kernel_and_its_output_shape() {
    assert_eq!(
        refusal(&conv_transpose(&[1, 2, 5], sizes(&[2, 3, 3])).ints("kernel_shape", &[3, 3])),
        "[ShapeInferenceError] Attribute kernel_shape has incorrect size"
    );
    // A named kernel size leaves no shape.
    assert_eq!(
        first(&conv_transpose(&[1, 2, 5], vec![Dim::Value(2), Dim::Value(3), param("k")])),
        Some((F32, None))
    );
    // An output shape smaller than the input stops after the batch and the channels.
    assert_eq!(
        first(&conv_transpose(&[1, 2, 5], sizes(&[2, 3, 3])).ints("output_shape", &[4])),
        some(F32, &[1, 3])
    );
    assert_eq!(
        first(&conv_transpose(&[1, 2, 5], sizes(&[2, 3, 3])).ints("output_shape", &[9])),
        some(F32, &[1, 3, 9])
    );
}

fn batch_norm(training: i64, outputs: &[&'static str]) -> OneNode {
    let mut node = op("BatchNormalization").version(15).input("x", F32, &[2, 3, 4]);
    for name in ["s", "b", "m", "v"] {
        node = node.input(name, F32, &[3]);
    }
    node.int("training_mode", training).outputs(outputs)
}

#[test]
fn batch_normalization_needs_the_outputs_of_its_mode() {
    assert_eq!(
        refusal(&batch_norm(1, &["y"])),
        "[ShapeInferenceError] This number of op outputs should be 3 when Training_mode = True, but it is not."
    );
    assert_eq!(
        refusal(&batch_norm(0, &["y", "m", "v"])),
        "[ShapeInferenceError] This number of op outputs should be 1 when Training_mode = False, but it is not."
    );
    let out = batch_norm(1, &["y", "m", "v"]).infer().expect("infers");
    assert_eq!(out[1], some(F32, &[3]));
    assert_eq!(out[2], some(F32, &[3]));
}

#[test]
fn dropout_needs_scalar_ratio_and_mode_and_gives_a_boolean_mask() {
    let dropout = || op("Dropout").input("x", F32, &[2, 3]);
    assert_eq!(
        refusal(&dropout().input("r", F32, &[1])),
        "[ShapeInferenceError] Ratio of Dropout must be a scalar."
    );
    assert_eq!(
        refusal(&dropout().input("r", F32, &[]).input("t", DataType::Bool, &[1])),
        "[ShapeInferenceError] training_mode of Dropout must be a scalar."
    );
    let out = dropout()
        .input("r", F32, &[])
        .input("t", DataType::Bool, &[])
        .outputs(&["y", "mask"])
        .infer();
    assert_eq!(out.expect("infers")[1], some(DataType::Bool, &[2, 3]));
    let out =
        op("Dropout").input_dims("x", F32, None).outputs(&["y", "mask"]).infer().expect("infers");
    assert_eq!(out[1], Some((DataType::Bool, None)));
    let out = op("Dropout")
        .version(10)
        .input("x", F32, &[2])
        .outputs(&["y", "mask"])
        .infer()
        .expect("infers");
    assert_eq!(out[1], some(DataType::Bool, &[2]));
    let out = op("Dropout").version(10).input_dims("x", F32, None).outputs(&["y", "mask"]).infer();
    assert_eq!(out.expect("infers")[1], Some((DataType::Bool, None)));
}

#[test]
fn flatten_counts_negative_axes_only_from_version_11() {
    let flatten = |version: i64, axis: i64| {
        op("Flatten").version(version).input("x", F32, &[2, 3, 4]).int("axis", axis)
    };
    assert_eq!(first(&flatten(13, -1)), some(F32, &[6, 4]));
    assert_eq!(
        refusal(&flatten(9, -1)),
        "[ShapeInferenceError] Invalid value(-1) for attribute 'axis'"
    );
    assert_eq!(
        refusal(&flatten(13, 4)),
        "[ShapeInferenceError] Invalid value(4) for attribute 'axis'"
    );
    assert_eq!(
        refusal(&flatten(13, -4)),
        "[ShapeInferenceError] Invalid value(-1) for attribute 'axis'"
    );
}

#[test]
fn normalizations_refuse_an_axis_before_the_first() {
    let layer =
        op("LayerNormalization").input("x", F32, &[2, 3]).input("s", F32, &[3]).int("axis", -3);
    assert_eq!(
        refusal(&layer),
        "[ShapeInferenceError] Unexpected axis value (-1) rank of first input is 2 in node LayerNormalization."
    );
    let out = op("LayerNormalization")
        .input_dims("x", F32, None)
        .input("s", F32, &[3])
        .outputs(&["y", "mean", "inv"])
        .infer()
        .expect("infers");
    assert_eq!(out[1], Some((F32, None)));
    let rms = |dims: Option<Vec<Dim>>| {
        op("RMSNormalization").version(23).input_dims("x", F32, dims).input("s", F32, &[3])
    };
    assert_eq!(
        refusal(&rms(Some(sizes(&[2, 3]))).int("axis", -3)),
        "[ShapeInferenceError] Unexpected axis value (-1) rank of first input is 2 in node RMSNormalization."
    );
    assert_eq!(first(&rms(Some(sizes(&[2, 3])))), some(F32, &[2, 3]));
    assert_eq!(first(&rms(None)), Some((F32, None)));
}

fn rotary(dims: Option<Vec<Dim>>) -> OneNode {
    op("RotaryEmbedding")
        .version(23)
        .input_dims("x", F32, dims)
        .input("cos", F32, &[8, 2])
        .input("sin", F32, &[8, 2])
        .input("pos", I64, &[1, 8])
}

#[test]
fn rotary_embedding_needs_three_or_four_dimensions_and_heads_for_three() {
    assert_eq!(
        refusal(&rotary(Some(sizes(&[8, 4])))),
        "[ShapeInferenceError] Input tensor must have at least 3 and at most 4 dimensions"
    );
    assert_eq!(
        refusal(&rotary(Some(sizes(&[1, 8, 4])))),
        "[ShapeInferenceError] Input shape is 3D, num_heads attribute must be provided"
    );
    assert_eq!(first(&rotary(Some(sizes(&[1, 8, 4]))).int("num_heads", 1)), some(F32, &[1, 8, 4]));
    assert_eq!(first(&rotary(None)), Some((F32, None)));
}

fn attention(q: &[usize], k: &[usize], v: &[usize]) -> OneNode {
    op("Attention").version(23).input("q", F32, q).input("k", F32, k).input("v", F32, v)
}

#[test]
fn attention_checks_the_ranks_of_its_inputs() {
    let msg = |m: &str| format!("[ShapeInferenceError] {m}");
    assert_eq!(
        refusal(&attention(&[2, 3], &[1, 2, 3, 4], &[1, 2, 3, 4])),
        msg("Inputs 0 (query) shall be 3 or 4 dimensions")
    );
    assert_eq!(
        refusal(&attention(&[1, 3, 8], &[1, 3, 8], &[1, 3, 8])),
        "[TypeInferenceError] 3D inputs expected to have q_num_heads attribute."
    );
    assert_eq!(
        refusal(&attention(&[1, 3, 8], &[1, 3, 8], &[1, 3, 8]).int("q_num_heads", 2)),
        "[TypeInferenceError] 3D inputs expected to have q_num_heads attribute."
    );
    assert_eq!(
        refusal(&attention(&[1, 2, 3, 4], &[3, 4], &[1, 2, 3, 4])),
        msg("Inputs 1 (key) shall be 3 or 4 dimensions")
    );
    assert_eq!(
        refusal(&attention(&[1, 2, 3, 4], &[1, 2, 3, 4], &[3, 4])),
        msg("Inputs 2 (value) shall be 3 or 4 dimensions")
    );
}

#[test]
fn attention_shapes_its_output_and_its_scores() {
    let out = attention(&[1, 2, 3, 4], &[1, 2, 5, 4], &[1, 2, 5, 6])
        .outputs(&["y", "", "", "qk"])
        .infer()
        .expect("infers");
    assert_eq!(out[0], some(F32, &[1, 2, 3, 6]));
    assert_eq!(out[3], some(F32, &[1, 2, 3, 5]));
    let out = attention(&[1, 3, 8], &[1, 5, 4], &[1, 5, 4])
        .int("q_num_heads", 2)
        .int("kv_num_heads", 1)
        .outputs(&["y", "", "", "qk"])
        .infer()
        .expect("infers");
    assert_eq!(out[0], some(F32, &[1, 3, 8]));
    assert_eq!(out[3], some(F32, &[1, 2, 3, 5]));
    let kv_heads_zero =
        attention(&[1, 3, 8], &[1, 5, 4], &[1, 5, 4]).int("q_num_heads", 2).int("kv_num_heads", 0);
    assert_eq!(first(&kv_heads_zero), some(F32, &[1, 3, 0]));
    // Value and query of different ranks give no shape.
    assert_eq!(first(&attention(&[1, 2, 3, 4], &[1, 2, 5, 4], &[1, 5, 4])), Some((F32, None)));
    let unshaped = op("Attention")
        .version(23)
        .input_dims("q", F32, None)
        .input("k", F32, &[1, 2, 5, 4])
        .input("v", F32, &[1, 2, 5, 4]);
    assert_eq!(first(&unshaped), Some((F32, None)));
}

fn with_past(past_key: &[usize], past_value: &[usize]) -> OneNode {
    attention(&[1, 2, 3, 4], &[1, 2, 5, 4], &[1, 2, 5, 6])
        .missing()
        .input("pk", F32, past_key)
        .input("pv", F32, past_value)
        .outputs(&["y", "present_k", "present_v", "qk"])
}

#[test]
fn attention_grows_its_present_state_by_the_past() {
    let out = with_past(&[1, 2, 7, 4], &[1, 2, 7, 6]).infer().expect("infers");
    assert_eq!(out[1], some(F32, &[1, 2, 12, 4]));
    assert_eq!(out[2], some(F32, &[1, 2, 12, 6]));
    assert_eq!(out[3], some(F32, &[1, 2, 3, 12]));
    assert_eq!(
        refusal(&with_past(&[2, 7, 4], &[1, 2, 7, 6])),
        "[ShapeInferenceError] The past_key input shall be 4 dimensions"
    );
    assert_eq!(
        refusal(&with_past(&[1, 2, 7, 4], &[2, 7, 6])),
        "[ShapeInferenceError] The past_value input shall be 4 dimensions"
    );
    // A past of a named length leaves the present without a shape.
    let named = attention(&[1, 2, 3, 4], &[1, 2, 5, 4], &[1, 2, 5, 6])
        .missing()
        .input_dims("pk", F32, Some(vec![Dim::Value(1), Dim::Value(2), param("p"), Dim::Value(4)]))
        .input("pv", F32, &[1, 2, 7, 6])
        .outputs(&["y", "present_k", "present_v"]);
    assert_eq!(named.infer().expect("infers")[1], Some((F32, None)));
    // Without the present value the past is not read.
    let out = attention(&[1, 2, 3, 4], &[1, 2, 5, 4], &[1, 2, 5, 6])
        .missing()
        .input("pk", F32, &[3])
        .input("pv", F32, &[3])
        .outputs(&["y", "present_k"])
        .infer()
        .expect("infers");
    assert_eq!(out[0], some(F32, &[1, 2, 3, 6]));
}
