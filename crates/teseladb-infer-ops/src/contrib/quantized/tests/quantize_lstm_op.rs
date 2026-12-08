// Origin: eb56297762f010e78db8cf3f274707c4070bf26bd6cae48465cfe947db8fb9bb
//! The original's tests of `test/contrib_ops/quantize_lstm_op_test.cc`, translated (026 FR-117, FR-128): each test
//! keeps its name, opset, data
//! and expected values.

use teseladb_names::ONNX_DOMAIN_CONTRIB;

use super::{QParams, QuantType, quantization_parameter, quantize_test_vector};
use crate::tests::support::{OpTester, RandomValueGenerator, dims};

// DynamicQuantLSTMTest.MismatchedWeightShapeIsRejected
// DynamicQuantLSTMTest.RejectsUnrepresentableOutputStrideBeforeAllocation (fix between 1.29.0 and 1.31.1, 026 T338)
#[test]
fn rejects_unrepresentable_output_stride_before_allocation() {
    let batch_size = (i32::MAX / 2 + 1) as usize;
    let hidden_size = 2usize;
    for direction in ["forward", "reverse", "bidirectional"] {
        let num_directions = if direction == "bidirectional" { 2 } else { 1 };
        let gates = 4 * hidden_size;
        let mut test = OpTester::with_domain("DynamicQuantizeLSTM", 1, ONNX_DOMAIN_CONTRIB);
        test.add_attribute_string("direction", direction);
        test.add_attribute_int("hidden_size", hidden_size as i64);
        test.add_input::<f32>(&[0, batch_size, 1], &[]);
        test.add_input::<u8>(&[num_directions, 1, gates], &vec![0; num_directions * gates]);
        test.add_input::<u8>(
            &[num_directions, hidden_size, gates],
            &vec![0; num_directions * gates * hidden_size],
        );
        test.add_optional_input_edge::<f32>();
        test.add_optional_input_edge::<i32>();
        test.add_optional_input_edge::<f32>();
        test.add_optional_input_edge::<f32>();
        test.add_optional_input_edge::<f32>();
        test.add_input::<f32>(&[num_directions], &vec![1.0; num_directions]);
        test.add_input::<u8>(&[num_directions], &vec![0; num_directions]);
        test.add_input::<f32>(&[num_directions], &vec![1.0; num_directions]);
        test.add_input::<u8>(&[num_directions], &vec![0; num_directions]);
        test.add_output::<f32>(&[0, num_directions, batch_size, hidden_size], &[]);
        test.add_optional_output_edge::<f32>();
        test.add_optional_output_edge::<f32>();
        test.run_expect_failure("LSTM output stride exceeds the maximum supported int value");
    }
}

#[test]
fn mismatched_weight_shape_is_rejected() {
    let mut test = OpTester::with_domain("DynamicQuantizeLSTM", 1, ONNX_DOMAIN_CONTRIB);
    let num_directions: i64 = 1;
    let seq_len: i64 = 1;
    let batch_size: i64 = 1;
    let input_size: i64 = 2;
    let actual_hidden: i64 = 2;
    let hidden_size: i64 = 3;
    test.add_attribute_strings("activations", &["sigmoid", "tanh", "tanh"]);
    test.add_attribute_string("direction", "forward");
    test.add_attribute_int("hidden_size", hidden_size);
    test.add_attribute_int("input_forget", 0);
    let x_dims: Vec<i64> = vec![seq_len, batch_size, input_size];
    let x_data: Vec<f32> = vec![0.1; seq_len as usize * batch_size as usize * input_size as usize];
    test.add_input::<f32>(&dims(&x_dims), &x_data);
    let w_dims: Vec<i64> = vec![num_directions, input_size, 4 * actual_hidden];
    let w_quant: Vec<u8> =
        vec![1; num_directions as usize * input_size as usize * 4 * actual_hidden as usize];
    test.add_input::<u8>(&dims(&w_dims), &w_quant);
    let r_dims: Vec<i64> = vec![num_directions, actual_hidden, 4 * actual_hidden];
    let r_quant: Vec<u8> =
        vec![1; num_directions as usize * actual_hidden as usize * 4 * actual_hidden as usize];
    test.add_input::<u8>(&dims(&r_dims), &r_quant);
    test.add_optional_input_edge::<f32>();
    test.add_optional_input_edge::<i32>();
    let initial_dims: Vec<i64> = vec![num_directions, batch_size, hidden_size];
    let initial_data: Vec<f32> =
        vec![0.0; num_directions as usize * batch_size as usize * hidden_size as usize];
    test.add_input::<f32>(&dims(&initial_dims), &initial_data);
    test.add_input::<f32>(&dims(&initial_dims), &initial_data);
    test.add_optional_input_edge::<f32>();
    let per_tensor_dims: Vec<i64> = vec![num_directions];
    test.add_input::<f32>(&dims(&per_tensor_dims), &vec![1.0; num_directions as usize]);
    test.add_input::<u8>(&dims(&per_tensor_dims), &vec![0; num_directions as usize]);
    test.add_input::<f32>(&dims(&per_tensor_dims), &vec![1.0; num_directions as usize]);
    test.add_input::<u8>(&dims(&per_tensor_dims), &vec![0; num_directions as usize]);
    let y_dims: Vec<i64> = vec![seq_len, num_directions, batch_size, hidden_size];
    test.add_output::<f32>(
        &dims(&y_dims),
        &vec![
            0.0;
            seq_len as usize
                * num_directions as usize
                * batch_size as usize
                * hidden_size as usize
        ],
    );
    let y_h_dims: Vec<i64> = vec![num_directions, batch_size, hidden_size];
    test.add_output::<f32>(
        &dims(&y_h_dims),
        &vec![0.0; num_directions as usize * batch_size as usize * hidden_size as usize],
    );
    let y_c_dims: Vec<i64> = vec![num_directions, batch_size, hidden_size];
    test.add_output::<f32>(
        &dims(&y_c_dims),
        &vec![0.0; num_directions as usize * batch_size as usize * hidden_size as usize],
    );
    test.run_expect_failure("Input W must have shape");
}

/// The original's `ApplyQDQ`: each of `channel_count` equal parts of `data` quantized to `Q` with the parameters of its
/// range (`GetQuantizationParameter<Q, true, per_channel>`) and dequantized again.
fn apply_qdq<Q: QuantType>(data: &[f32], channel_count: usize, per_channel: bool) -> Vec<f32> {
    let size_per_dir = data.len() / channel_count;
    data.chunks(size_per_dir)
        .flat_map(|part| {
            let (scale, zp) = quantization_parameter::<Q>(part, true, per_channel);
            quantize_test_vector(part, QParams { scale, zero_point: zp })
                .into_iter()
                .map(move |q| (q.to_i32() - zp.to_i32()) as f32 * scale)
        })
        .collect()
}

/// The original's `QuantizeWeight`: `w` (`num_direction` matrices of `row` by `col`) quantized per direction or per
/// row, then each matrix transposed to `col` by `row`. Gives the quantized weights, the scales and the zero points.
fn quantize_weight<Q: QuantType>(
    w: &[f32],
    num_direction: usize,
    row: usize,
    col: usize,
    per_channel: bool,
) -> (Vec<Q>, Vec<f32>, Vec<Q>) {
    let quant_span = if per_channel { col } else { row * col };
    let mut w_quant_tmp = Vec::with_capacity(w.len());
    let (mut scale, mut zp) = (Vec::new(), Vec::new());
    for part in w.chunks(quant_span) {
        let (s, z) = quantization_parameter::<Q>(part, true, per_channel);
        w_quant_tmp.extend(quantize_test_vector(part, QParams { scale: s, zero_point: z }));
        scale.push(s);
        zp.push(z);
    }
    let mut w_quant = Vec::with_capacity(w.len());
    for dir in w_quant_tmp.chunks(row * col).take(num_direction) {
        for c in 0..col {
            for r in 0..row {
                w_quant.push(dir[r * col + c]);
            }
        }
    }
    (w_quant, scale, zp)
}

/// The inputs of one LSTM of the tests.
struct LstmData<'a> {
    input_size: usize,
    batch_size: usize,
    hidden_size: usize,
    x: &'a [f32],
    w: &'a [f32],
    r: &'a [f32],
    b: Option<&'a [f32]>,
    p: Option<&'a [f32]>,
    initial_h: &'a [f32],
    initial_c: &'a [f32],
    direction: &'a str,
    activations: &'a [&'a str],
}

/// The original's `ComputeRefOutput`: the standard LSTM (opset 7) of the quantized and dequantized inputs, its Y, Y_h
/// and Y_c taken as the expected outputs.
fn compute_ref_output<Q: QuantType>(
    d: &LstmData<'_>,
    w_per_channel: bool,
    r_per_channel: bool,
) -> Vec<Vec<f32>> {
    let num_directions = if d.direction == "bidirectional" { 2 } else { 1 };
    let (b, h, i) = (d.batch_size, d.hidden_size, d.input_size);
    let mut test = OpTester::with_opset("LSTM", 7);
    test.add_attribute_strings("activations", d.activations);
    test.add_attribute_string("direction", d.direction);
    test.add_attribute_int("hidden_size", h as i64);
    test.add_attribute_int("input_forget", 0);
    test.add_input::<f32>(&[1, b, i], &apply_qdq::<u8>(d.x, 1, false));
    let w_channels = if w_per_channel { num_directions * 4 * h } else { num_directions };
    test.add_input::<f32>(
        &[num_directions, 4 * h, i],
        &apply_qdq::<Q>(d.w, w_channels, w_per_channel),
    );
    let r_channels = if r_per_channel { num_directions * 4 * h } else { num_directions };
    test.add_input::<f32>(
        &[num_directions, 4 * h, h],
        &apply_qdq::<Q>(d.r, r_channels, r_per_channel),
    );
    match d.b {
        Some(bias) => test.add_input::<f32>(&[num_directions, 8 * h], bias),
        None => test.add_optional_input_edge::<f32>(),
    };
    test.add_optional_input_edge::<i32>();
    test.add_input::<f32>(
        &[num_directions, b, h],
        &apply_qdq::<u8>(d.initial_h, num_directions, false),
    );
    test.add_input::<f32>(&[num_directions, b, h], d.initial_c);
    match d.p {
        Some(p) if !p.is_empty() => test.add_input::<f32>(&[num_directions, 3 * h], p),
        _ => test.add_optional_input_edge::<f32>(),
    };
    test.add_output::<f32>(&[1, num_directions, b, h], &vec![0.0; num_directions * b * h]);
    test.add_output::<f32>(&[num_directions, b, h], &vec![0.0; num_directions * b * h]);
    test.add_output::<f32>(&[num_directions, b, h], &vec![0.0; num_directions * b * h]);
    let outputs = test.outputs().unwrap_or_else(|e| panic!("the reference LSTM: {e}"));
    outputs.iter().map(|t| t.to_vec::<f32>().expect("float outputs")).collect()
}

/// The original's `RunQuantLSTM` with every argument. Its seed is left to the clock (a fixed one here, so that a
/// failure repeats).
#[allow(clippy::too_many_arguments)]
fn run_quant_lstm<Q: QuantType>(
    (input_size, batch_size, hidden_size): (usize, usize, usize),
    has_bias: bool,
    has_p: bool,
    is_initializer_w: bool,
    is_initializer_r: bool,
    w_per_channel: bool,
    r_per_channel: bool,
    direction: &str,
) -> OpTester {
    const CLOCK_SEED: u32 = 0;
    let num_directions = if direction == "bidirectional" { 2 } else { 1 };
    let activations: &[&str] = if num_directions == 2 {
        &["sigmoid", "tanh", "tanh", "sigmoid", "tanh", "tanh"]
    } else {
        &["sigmoid", "tanh", "tanh"]
    };
    let (b, h, i) = (batch_size, hidden_size, input_size);
    let mut test = OpTester::with_domain("DynamicQuantizeLSTM", 1, ONNX_DOMAIN_CONTRIB);
    test.add_attribute_strings("activations", activations);
    test.add_attribute_string("direction", direction);
    test.add_attribute_int("hidden_size", h as i64);
    test.add_attribute_int("input_forget", 0);
    let mut rand_gen = RandomValueGenerator::new(CLOCK_SEED);
    let x_data = rand_gen.gaussian(b * i, 0.0, 0.25);
    test.add_input::<f32>(&[1, b, i], &x_data);
    let w_data = rand_gen.gaussian(num_directions * 4 * h * i, 0.0, 0.25);
    let (w_quant, w_scale, w_zp) =
        quantize_weight::<Q>(&w_data, num_directions, 4 * h, i, w_per_channel);
    test.add_input_initializer::<Q>(&[num_directions, i, 4 * h], &w_quant, is_initializer_w);
    let r_data = rand_gen.gaussian(num_directions * 4 * h * h, 0.0, 0.25);
    let (r_quant, r_scale, r_zp) =
        quantize_weight::<Q>(&r_data, num_directions, 4 * h, h, r_per_channel);
    test.add_input_initializer::<Q>(&[num_directions, h, 4 * h], &r_quant, is_initializer_r);
    let b_data =
        if has_bias { rand_gen.gaussian(num_directions * 8 * h, 0.0, 0.25) } else { Vec::new() };
    if has_bias {
        test.add_input::<f32>(&[num_directions, 8 * h], &b_data);
    } else {
        test.add_optional_input_edge::<f32>();
    }
    test.add_optional_input_edge::<i32>();
    let initial_h_data = rand_gen.gaussian(num_directions * b * h, 0.0, 0.25);
    test.add_input::<f32>(&[num_directions, b, h], &initial_h_data);
    let initial_c_data = rand_gen.gaussian(num_directions * b * h, 0.0, 0.25);
    test.add_input::<f32>(&[num_directions, b, h], &initial_c_data);
    let p_data =
        if has_p { rand_gen.gaussian(num_directions * 3 * h, 0.0, 0.25) } else { Vec::new() };
    if has_p {
        test.add_input::<f32>(&[num_directions, 3 * h], &p_data);
    } else {
        test.add_optional_input_edge::<f32>();
    }
    let dims_of = |per_channel: bool| {
        if per_channel { vec![num_directions, 4 * h] } else { vec![num_directions] }
    };
    test.add_input::<f32>(&dims_of(w_per_channel), &w_scale);
    test.add_input::<Q>(&dims_of(w_per_channel), &w_zp);
    test.add_input::<f32>(&dims_of(r_per_channel), &r_scale);
    test.add_input::<Q>(&dims_of(r_per_channel), &r_zp);
    let expected = compute_ref_output::<Q>(
        &LstmData {
            input_size: i,
            batch_size: b,
            hidden_size: h,
            x: &x_data,
            w: &w_data,
            r: &r_data,
            b: has_bias.then_some(&b_data[..]),
            p: has_p.then_some(&p_data[..]),
            initial_h: &initial_h_data,
            initial_c: &initial_c_data,
            direction,
            activations,
        },
        w_per_channel,
        r_per_channel,
    );
    test.add_output::<f32>(&[1, num_directions, b, h], &expected[0]);
    test.add_output::<f32>(&[num_directions, b, h], &expected[1]);
    test.add_output::<f32>(&[num_directions, b, h], &expected[2]);
    test
}

/// The original's `RunQuantLSTM(input_size, batch_size, hidden_size, per_channel)`: with and without bias and
/// peepholes, weights as inputs and as weights of the graph, forward and bidirectional.
fn run_quant_lstm_all<Q: QuantType>(sizes: (usize, usize, usize), per_channel: bool) {
    run_quant_lstm_sample::<Q>(sizes, per_channel, 1);
}

/// [`run_quant_lstm_all`] over every `stride`-th of its eight cases under Miri
/// ([`crate::tests::miri_sample::sample`]); natively over all of them.
fn run_quant_lstm_sample<Q: QuantType>(
    sizes: (usize, usize, usize),
    per_channel: bool,
    stride: usize,
) {
    let cases = [(false, false), (false, true), (true, false), (true, true)]
        .into_iter()
        .flat_map(|case| ["forward", "bidirectional"].map(|direction| (case, direction)));
    for ((has_bias_and_p, prepacking), direction) in
        crate::tests::miri_sample::sample(cases, stride)
    {
        let (b, p, w, r, pc) =
            (has_bias_and_p, has_bias_and_p, prepacking, prepacking, per_channel);
        run_quant_lstm::<Q>(sizes, b, p, w, r, pc, pc, direction).run();
    }
}

// DynamicQuantLSTMTest.SmallSize
#[test]
fn small_size() {
    run_quant_lstm_all::<i8>((2, 1, 16), false);
    run_quant_lstm_all::<i8>((2, 1, 16), true);
    run_quant_lstm_all::<u8>((2, 1, 16), false);
}

// DynamicQuantLSTMTest.LargeSize
#[test]
fn large_size() {
    // Under Miri, where the 24 runs took hours, the same size over every third case and one batch: no bias, then the
    // packed weights both ways, then bias and packed weights forward (small_size runs every case). A native run checks
    // both batches.
    for batch in crate::tests::miri_sample::both(3, 1) {
        let sizes = (12, batch, 278);
        run_quant_lstm_sample::<i8>(sizes, false, LARGE_MIRI_STRIDE);
        run_quant_lstm_sample::<i8>(sizes, true, LARGE_MIRI_STRIDE);
        run_quant_lstm_sample::<u8>(sizes, false, LARGE_MIRI_STRIDE);
    }
}

/// Every this many cases of [`large_size`] run under Miri.
const LARGE_MIRI_STRIDE: usize = 3;

// DynamicQuantLSTMTest.SharedPrepackedWeights: the sharing of pre-packed weights between sessions is the original
// session's; here W and R are packed when the kernel is built, and the test checks that both were and that the run
// gives the reference's outputs.
#[test]
fn shared_prepacked_weights() {
    let mut test =
        run_quant_lstm::<i8>((2, 1, 16), false, false, true, true, false, false, "forward");
    test.set_pre_pack(true);
    test.run();
    assert_eq!(test.pre_packed_weights(), 2);
}

/// The original's `RunQuantLSTMExpectInvalidRecurrenceQuantParam`: a run that the kernel's check of the recurrence
/// quantization parameters refuses with `expected_error`.
fn run_quant_lstm_expect_invalid_recurrence_quant_param(
    r_scale_dims: &[usize],
    r_zp_dims: &[usize],
    expected_error: &str,
    num_directions: usize,
    r_zp_values: &[u8],
) {
    let (input_size, hidden_size, batch_size, seq_len) = (2usize, 2usize, 1usize, 1usize);
    let count = |dims: &[usize]| dims.iter().product::<usize>();
    let direction = if num_directions == 2 { "bidirectional" } else { "forward" };
    let activations: &[&str] = if num_directions == 2 {
        &["sigmoid", "tanh", "tanh", "sigmoid", "tanh", "tanh"]
    } else {
        &["sigmoid", "tanh", "tanh"]
    };
    let mut test = OpTester::with_domain("DynamicQuantizeLSTM", 1, ONNX_DOMAIN_CONTRIB);
    test.add_attribute_strings("activations", activations);
    test.add_attribute_string("direction", direction);
    test.add_attribute_int("hidden_size", hidden_size as i64);
    test.add_attribute_int("input_forget", 0);
    let x_dims = [seq_len, batch_size, input_size];
    test.add_input::<f32>(&x_dims, &vec![0.0; count(&x_dims)]);
    let w_dims = [num_directions, input_size, 4 * hidden_size];
    test.add_input::<u8>(&w_dims, &vec![0; count(&w_dims)]);
    let r_dims = [num_directions, hidden_size, 4 * hidden_size];
    test.add_input::<u8>(&r_dims, &vec![0; count(&r_dims)]);
    test.add_optional_input_edge::<f32>();
    test.add_optional_input_edge::<i32>();
    let state_dims = [num_directions, batch_size, hidden_size];
    test.add_input::<f32>(&state_dims, &vec![0.0; count(&state_dims)]);
    test.add_input::<f32>(&state_dims, &vec![0.0; count(&state_dims)]);
    test.add_optional_input_edge::<f32>();
    test.add_input::<f32>(&[num_directions], &vec![1.0; num_directions]);
    test.add_input::<u8>(&[num_directions], &vec![0; num_directions]);
    let r_zp =
        if r_zp_values.is_empty() { vec![0; count(r_zp_dims)] } else { r_zp_values.to_vec() };
    test.add_input::<f32>(r_scale_dims, &vec![1.0; count(r_scale_dims)]);
    test.add_input::<u8>(r_zp_dims, &r_zp);
    let y_dims = [seq_len, num_directions, batch_size, hidden_size];
    test.add_output::<f32>(&y_dims, &vec![0.0; count(&y_dims)]);
    test.add_output::<f32>(&state_dims, &vec![0.0; count(&state_dims)]);
    test.add_output::<f32>(&state_dims, &vec![0.0; count(&state_dims)]);
    test.run_expect_failure(expected_error);
}

// DynamicQuantLSTMTest.RejectsInconsistentRecurrenceZeroPointShape
#[test]
fn rejects_inconsistent_recurrence_zero_point_shape() {
    run_quant_lstm_expect_invalid_recurrence_quant_param(
        &[1],
        &[2],
        "Input R_zero_point must have shape",
        1,
        &[],
    );
}

// DynamicQuantLSTMTest.RejectsInconsistentRecurrenceScaleShape
#[test]
fn rejects_inconsistent_recurrence_scale_shape() {
    run_quant_lstm_expect_invalid_recurrence_quant_param(
        &[2],
        &[1],
        "Input R_scale must have shape",
        1,
        &[],
    );
}

// DynamicQuantLSTMTest.RejectsInconsistentPerChannelRecurrenceShape
#[test]
fn rejects_inconsistent_per_channel_recurrence_shape() {
    run_quant_lstm_expect_invalid_recurrence_quant_param(
        &[1, 8],
        &[1, 3],
        "Input R_zero_point must have shape",
        1,
        &[],
    );
    run_quant_lstm_expect_invalid_recurrence_quant_param(
        &[1, 3],
        &[1, 8],
        "Input R_scale must have shape",
        1,
        &[],
    );
}

// DynamicQuantLSTMTest.RejectsInconsistentRecurrenceQuantParamBidirectional
#[test]
fn rejects_inconsistent_recurrence_quant_param_bidirectional() {
    run_quant_lstm_expect_invalid_recurrence_quant_param(
        &[2],
        &[1],
        "Input R_zero_point must have shape",
        2,
        &[],
    );
}

// DynamicQuantLSTMTest.RejectsNonConstantPerChannelRecurrenceZeroPoint
#[test]
fn rejects_non_constant_per_channel_recurrence_zero_point() {
    run_quant_lstm_expect_invalid_recurrence_quant_param(
        &[1, 8],
        &[1, 8],
        "RecurrentWeight point must be constant",
        1,
        &[0, 1, 0, 0, 0, 0, 0, 0],
    );
}

// DynamicQuantLSTMTest.AcceptsMixedGranularityRecurrenceQuantParam
#[test]
fn accepts_mixed_granularity_recurrence_quant_param() {
    run_quant_lstm::<i8>((2, 1, 16), false, false, false, false, false, true, "forward").run();
    run_quant_lstm::<i8>((2, 1, 16), false, false, false, false, true, false, "forward").run();
}
