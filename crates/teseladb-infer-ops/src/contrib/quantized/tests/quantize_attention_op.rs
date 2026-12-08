// Origin: f66b7a07d8fd46306b34fd53be0edea2edbbd7f49f1a14f5d6b90834328cc83b
//! The original's tests of `test/contrib_ops/quantize_attention_op_test.cc`, translated (026 FR-117, FR-128): each
//! test keeps its name, opset, data
//! and expected values.
//! Out with their execution provider (they run only on another provider of the original): QAttentionBatch1_Float16,
//! QAttentionUnidirectional_CUDA and the DNNL tests; `RunQAttentionAll` runs here its two CPU pairs of types.

use teseladb_names::ONNX_DOMAIN_CONTRIB;

use super::{QParams, QuantType, quantize_linear_params, quantize_test_vector, uniform_int};
use crate::tests::support::{OpTester, RandomValueGenerator, dims};

use crate::contrib::encoder::attention_tests::{Reference, ReferenceMask, reference_attention};

fn run_q_attention_invalid_per_column_shapes(
    weight_scale_dims: &[i64],
    weight_scale_data: &[f32],
    weight_zp_dims: &[i64],
    weight_zp_data: &[u8],
    expected_error_substring: &'static str,
) {
    let batch_size: i64 = 1;
    let sequence_length: i64 = 2;
    let hidden_size: i64 = 4;
    let number_of_heads: i64 = 2;
    let input_dims: Vec<i64> = vec![batch_size, sequence_length, hidden_size];
    let weights_dims: Vec<i64> = vec![hidden_size, 3 * hidden_size];
    let bias_dims: Vec<i64> = vec![3 * hidden_size];
    let input_data: Vec<u8> =
        vec![128; batch_size as usize * sequence_length as usize * hidden_size as usize];
    let weight_data: Vec<u8> = vec![128; hidden_size as usize * 3 * hidden_size as usize];
    let bias_data: Vec<f32> = vec![0.0; 3 * hidden_size as usize];
    let mut test = OpTester::with_domain("QAttention", 1, ONNX_DOMAIN_CONTRIB);
    test.add_attribute_int("num_heads", number_of_heads);
    test.add_input::<u8>(&dims(&input_dims), &input_data);
    test.add_input::<u8>(&dims(&weights_dims), &weight_data);
    test.add_input::<f32>(&dims(&bias_dims), &bias_data);
    test.add_input::<f32>(&[1], &[0.1]);
    test.add_input::<f32>(&dims(weight_scale_dims), weight_scale_data);
    test.add_optional_input_edge::<i32>();
    test.add_input::<u8>(&[1], &[128]);
    test.add_input::<u8>(&dims(weight_zp_dims), weight_zp_data);
    let output_dims: Vec<i64> = vec![batch_size, sequence_length, hidden_size];
    let dummy_output: Vec<f32> =
        vec![0.0; batch_size as usize * sequence_length as usize * hidden_size as usize];
    test.add_output::<f32>(&dims(&output_dims), &dummy_output);
    test.run_expect_failure(expected_error_substring);
}

fn run_q_attention_expect_failure(
    hidden_size_x3: i64,
    num_heads_attr: i64,
    expected_error_substring: &'static str,
) {
    let batch_size: i64 = 1;
    let sequence_length: i64 = 2;
    let input_hidden_size: i64 = 8;
    let hidden_size: i64 = hidden_size_x3 / 3;
    let input_dims: Vec<i64> = vec![batch_size, sequence_length, input_hidden_size];
    let weights_dims: Vec<i64> = vec![input_hidden_size, hidden_size_x3];
    let bias_dims: Vec<i64> = vec![hidden_size_x3];
    let input_data: Vec<u8> =
        vec![128; batch_size as usize * sequence_length as usize * input_hidden_size as usize];
    let weight_data: Vec<u8> = vec![128; input_hidden_size as usize * hidden_size_x3 as usize];
    let bias_data: Vec<f32> = vec![0.0; hidden_size_x3 as usize];
    let mut test = OpTester::with_domain("QAttention", 1, ONNX_DOMAIN_CONTRIB);
    test.add_attribute_int("num_heads", num_heads_attr);
    test.add_input::<u8>(&dims(&input_dims), &input_data);
    test.add_input::<u8>(&dims(&weights_dims), &weight_data);
    test.add_input::<f32>(&dims(&bias_dims), &bias_data);
    test.add_input::<f32>(&[1], &[0.1]);
    test.add_input::<f32>(&[1], &[0.1]);
    test.add_optional_input_edge::<i32>();
    test.add_input::<u8>(&[1], &[128]);
    test.add_input::<u8>(&[1], &[128]);
    let output_dims: Vec<i64> = vec![batch_size, sequence_length, hidden_size];
    let dummy_output: Vec<f32> =
        vec![0.0; batch_size as usize * sequence_length as usize * hidden_size as usize];
    test.add_output::<f32>(&dims(&output_dims), &dummy_output);
    test.run_expect_failure(expected_error_substring);
}

// QAttentionTest.InvalidWeightScalePerColumnShape
#[test]
fn invalid_weight_scale_per_column_shape() {
    run_q_attention_invalid_per_column_shapes(
        &[2],
        &[0.1, 0.1],
        &[1],
        &[128],
        "'weight_scale' must be a scalar or a 1D tensor of size 3 * hidden_size",
    );
}

// QAttentionTest.InvalidWeightScalePerColumnRank
#[test]
fn invalid_weight_scale_per_column_rank() {
    run_q_attention_invalid_per_column_shapes(
        &[3, 4],
        &[0.1; 12],
        &[1],
        &[128],
        "'weight_scale' must be a scalar or a 1D tensor of size 3 * hidden_size",
    );
}

// QAttentionTest.InvalidWeightZeroPointPerColumnShape
#[test]
fn invalid_weight_zero_point_per_column_shape() {
    run_q_attention_invalid_per_column_shapes(
        &[1],
        &[0.1],
        &[2],
        &[128, 128],
        "'weight_zero_point' must be a scalar or a 1D tensor of size 3 * hidden_size",
    );
}

// QAttentionTest.InvalidWeightZeroPointPerColumnRank
#[test]
fn invalid_weight_zero_point_per_column_rank() {
    run_q_attention_invalid_per_column_shapes(
        &[1],
        &[0.1],
        &[3, 4],
        &[128; 12],
        "'weight_zero_point' must be a scalar or a 1D tensor of size 3 * hidden_size",
    );
}

// QAttentionTest.InvalidBiasDimNotMultipleOfThree
#[test]
fn invalid_bias_dim_not_multiple_of_three() {
    run_q_attention_expect_failure(13, 1, "must be a multiple of 3");
}

// QAttentionTest.InvalidHiddenSizeNotDivisibleByNumHeads
#[test]
fn invalid_hidden_size_not_divisible_by_num_heads() {
    run_q_attention_expect_failure(12, 3, "hidden_size should be divisible by num_heads");
}

// QAttentionTest.InvalidNumHeadsOverflowsInt
#[test]
fn invalid_num_heads_overflows_int() {
    run_q_attention_expect_failure(12, i64::from(i32::MAX) + 1, "narrowing_error");
}

/// The original's `RunQAttention` on the CPU, in float: with a scale of zero the input and the weights are quantized
/// over their range with zero (`QuantizeLinearTestVector`), else with the given parameters.
#[allow(clippy::too_many_arguments)]
fn run_q_attention<I: QuantType, W: QuantType>(
    input_data: &[f32],
    weights_data: &[f32],
    bias_data: &[f32],
    mask_index_data: &[i32],
    output_data: &[f32],
    input_quant_params: QParams<I>,
    weight_quant_params: QParams<W>,
    (batch_size, sequence_length, hidden_size, number_of_heads): (usize, usize, usize, i64),
    is_unidirectional: bool,
    input_hidden_size: usize,
) {
    let input_hidden_size = if input_hidden_size == 0 { hidden_size } else { input_hidden_size };
    let mut tester = OpTester::with_domain("QAttention", 1, ONNX_DOMAIN_CONTRIB);
    tester.add_attribute_int("num_heads", number_of_heads);
    if is_unidirectional {
        tester.add_attribute_int("unidirectional", 1);
    }
    let input_dims = [batch_size, sequence_length, input_hidden_size];
    let weights_dims = [input_hidden_size, 3 * hidden_size];
    let (input, input_params, weights, weight_params) = if input_quant_params.scale != 0.0 {
        (
            quantize_test_vector(input_data, input_quant_params),
            input_quant_params,
            quantize_test_vector(weights_data, weight_quant_params),
            weight_quant_params,
        )
    } else {
        let (input, input_params) = quantize_linear_params::<I>(input_data);
        let (weights, weight_params) = quantize_linear_params::<W>(weights_data);
        (input, input_params, weights, weight_params)
    };
    tester.add_input::<I>(&input_dims, &input);
    tester.add_input::<W>(&weights_dims, &weights);
    tester.add_input::<f32>(&[3 * hidden_size], bias_data);
    tester.add_input::<f32>(&[1], &[input_params.scale]);
    tester.add_input::<f32>(&[1], &[weight_params.scale]);
    tester.add_output::<f32>(&[batch_size, sequence_length, hidden_size], output_data);
    tester.set_output_abs_err(0.005);
    if mask_index_data.is_empty() {
        tester.add_optional_input_edge::<i32>();
    } else {
        tester.add_input::<i32>(&[batch_size], mask_index_data);
    }
    tester.add_input::<I>(&[1], &[input_params.zero_point]);
    tester.add_input::<W>(&[1], &[weight_params.zero_point]);
    tester.run();
}

/// The data of one of the original's QAttention tests.
struct QAttentionData<'a> {
    input: &'a [f32],
    weight: &'a [f32],
    bias: &'a [f32],
    mask_index: &'a [i32],
    output: &'a [f32],
    batch_size: usize,
    sequence_length: usize,
    hidden_size: usize,
    number_of_heads: i64,
}

/// The original's `RunQAttentionU8U8`: scale 0.1 and zero point 128 for both, or parameters over the range.
fn run_q_attention_u8u8(
    d: &QAttentionData<'_>,
    use_special_quantize_parameter: bool,
    is_unidirectional: bool,
    input_hidden_size: usize,
) {
    let (input_params, weight_params) = if use_special_quantize_parameter {
        (QParams { scale: 0.1, zero_point: 128u8 }, QParams { scale: 0.1, zero_point: 128u8 })
    } else {
        (QParams { scale: 0.0, zero_point: 0u8 }, QParams { scale: 0.0, zero_point: 0u8 })
    };
    let shape = (d.batch_size, d.sequence_length, d.hidden_size, d.number_of_heads);
    run_q_attention::<u8, u8>(
        d.input,
        d.weight,
        d.bias,
        d.mask_index,
        d.output,
        input_params,
        weight_params,
        shape,
        is_unidirectional,
        input_hidden_size,
    );
}

/// The original's `RunQAttentionU8S8`: scale 0.1 and zero points 128 and 1, or parameters over the range.
fn run_q_attention_u8s8(
    d: &QAttentionData<'_>,
    use_special_quantize_parameter: bool,
    is_unidirectional: bool,
    input_hidden_size: usize,
) {
    let (input_params, weight_params) = if use_special_quantize_parameter {
        (QParams { scale: 0.1, zero_point: 128u8 }, QParams { scale: 0.1, zero_point: 1i8 })
    } else {
        (QParams { scale: 0.0, zero_point: 0u8 }, QParams { scale: 0.0, zero_point: 0i8 })
    };
    let shape = (d.batch_size, d.sequence_length, d.hidden_size, d.number_of_heads);
    run_q_attention::<u8, i8>(
        d.input,
        d.weight,
        d.bias,
        d.mask_index,
        d.output,
        input_params,
        weight_params,
        shape,
        is_unidirectional,
        input_hidden_size,
    );
}

/// The original's `RunQAttentionAll` on the CPU: the two pairs of types (the other providers' runs are theirs).
fn run_q_attention_all(d: &QAttentionData<'_>, input_hidden_size: usize) {
    run_q_attention_u8u8(d, true, false, input_hidden_size);
    run_q_attention_u8s8(d, true, false, input_hidden_size);
}

const INPUT_DATA: [f32; 8] = [0.8, -0.5, 0.0, 1.0, 0.5, 0.2, 0.3, -0.6];

const WEIGHT_DATA: [f32; 48] = [
    0.1, -0.2, 0.3, 1.0, 1.1, 0.3, 0.5, 0.2, 0.3, -0.6, 1.5, 2.0, 0.5, 0.1, 0.4, 1.6, 1.0, 2.0,
    0.4, 0.8, 0.9, 0.1, -1.3, 0.7, 0.3, 0.2, 4.0, 2.2, 1.6, 1.1, 0.7, 0.2, 0.4, 1.0, 1.2, 0.5, 0.2,
    0.1, 0.4, 1.6, 2.4, 3.3, 2.1, 4.2, 8.4, 0.0, 2.1, 3.2,
];

const BIAS_DATA: [f32; 12] = [-0.5, 0.6, 1.2, 2.1, 0.5, 0.7, 0.2, 1.2, 0.5, 0.4, 0.3, 1.2];

const OUTPUT_DATA: [f32; 8] =
    [3.1495984, 0.10843669, 4.25, 5.6499996, 3.969679, 0.073143676, 4.2499995, 5.649999];

fn batch1(mask_index: &[i32]) -> QAttentionData<'_> {
    QAttentionData {
        input: &INPUT_DATA,
        weight: &WEIGHT_DATA,
        bias: &BIAS_DATA,
        mask_index,
        output: &OUTPUT_DATA,
        batch_size: 1,
        sequence_length: 2,
        hidden_size: 4,
        number_of_heads: 2,
    }
}

// QAttentionTest.QAttentionBatch1
#[test]
fn q_attention_batch1() {
    run_q_attention_all(&batch1(&[2]), 0);
}

// QAttentionTest.QAttentionBatch2
#[test]
fn q_attention_batch2() {
    let input = INPUT_DATA.repeat(2);
    let output = OUTPUT_DATA.repeat(2);
    run_q_attention_all(
        &QAttentionData { input: &input, output: &output, batch_size: 2, ..batch1(&[2, 2]) },
        0,
    );
}

// QAttentionTest.QAttentionMaskPartialSequence
#[test]
fn q_attention_mask_partial_sequence() {
    let output: [f32; 8] =
        [8.69, -0.13000003, 4.25, 5.6499996, 8.69, -0.13000003, 4.2499995, 5.649999];
    run_q_attention_all(&QAttentionData { output: &output, ..batch1(&[1]) }, 0);
}

// QAttentionTest.QAttentionMaskExceedSequence
#[test]
fn q_attention_mask_exceed_sequence() {
    run_q_attention_all(&batch1(&[3]), 0);
}

// QAttentionTest.QAttentionNoMaskIndex
#[test]
fn q_attention_no_mask_index() {
    run_q_attention_all(&batch1(&[]), 0);
}

const UNIDIRECTIONAL_INPUT: [f32; 8] = [
    0.91099896,
    -0.1829446,
    -0.3659484,
    0.28410032,
    -0.12125026,
    -0.6616009,
    0.38809127,
    -0.22455512,
];

const UNIDIRECTIONAL_WEIGHT: [f32; 48] = [
    -0.26592362,
    0.2789675,
    0.72805166,
    0.5095168,
    0.20417947,
    -0.47518414,
    0.43815532,
    0.6015353,
    -0.114969574,
    -0.17733477,
    0.30928606,
    0.5648413,
    0.8960388,
    -0.27270448,
    0.14847396,
    -0.17960812,
    0.1788955,
    0.9993876,
    0.39435136,
    -0.24844,
    -0.12958767,
    0.22043331,
    0.17204843,
    0.22024006,
    0.5936845,
    0.17100939,
    -0.39674523,
    -0.15914507,
    0.14461797,
    -0.20505407,
    0.12749597,
    0.321397,
    0.13995846,
    -0.10619818,
    0.45285577,
    0.45598602,
    -0.71525455,
    0.109454446,
    -0.15825303,
    -0.2646342,
    0.9208509,
    0.7014948,
    -0.19062495,
    -0.24360456,
    -0.9368397,
    0.7878212,
    0.2973635,
    0.11210034,
];

const UNIDIRECTIONAL_BIAS: [f32; 12] = [
    -0.054097984,
    -0.0644474,
    0.031128775,
    -0.082882226,
    0.07840359,
    0.03914358,
    -0.45591456,
    -0.118760556,
    0.3670335,
    0.028461361,
    -0.08913631,
    0.28048715,
];

fn unidirectional(output: &[f32]) -> QAttentionData<'_> {
    QAttentionData {
        input: &UNIDIRECTIONAL_INPUT,
        weight: &UNIDIRECTIONAL_WEIGHT,
        bias: &UNIDIRECTIONAL_BIAS,
        mask_index: &[],
        output,
        batch_size: 1,
        sequence_length: 2,
        hidden_size: 4,
        number_of_heads: 2,
    }
}

// QAttentionTest.QAttentionUnidirectional_U8U8
#[test]
fn q_attention_unidirectional_u8u8() {
    let output: [f32; 8] = [
        -0.02771616,
        0.091021925,
        0.080938525,
        0.61913836,
        0.36089283,
        -0.1165369,
        -0.030121457,
        0.40923327,
    ];
    run_q_attention_u8u8(&unidirectional(&output), false, true, 0);
}

// QAttentionTest.QAttentionUnidirectional_U8S8
#[test]
fn q_attention_unidirectional_u8s8() {
    let output: [f32; 8] = [
        -0.029270321,
        0.08910572,
        0.08438177,
        0.62047166,
        0.36089283,
        -0.11732139,
        -0.029981952,
        0.40998253,
    ];
    run_q_attention_u8s8(&unidirectional(&output), false, true, 0);
}

/// The original's `Gaussian<TInt>(dims, mean, stddev, min, max)`: normal draws in floats, rounded half away from zero
/// and clamped.
fn gaussian_int<T: QuantType>(
    random: &mut RandomValueGenerator,
    count: usize,
    mean: i32,
    stddev: i32,
    (min, max): (i32, i32),
) -> Vec<T> {
    random
        .gaussian(count, mean as f32, stddev as f32)
        .into_iter()
        .map(|v| T::clamp_from_i32((v.round() as i64).clamp(i64::from(min), i64::from(max)) as i32))
        .collect()
}

/// The original's `TestQuantizedAttentionPastState`, its seed left to the clock (a fixed one here, so that a failure
/// repeats). Its reference model is the float Attention of the dequantized input and weights; here that is the
/// operator's definition, with the original's tolerance of 0.0002 on the output and the present state.
#[allow(clippy::too_many_arguments)]
fn test_quantized_attention_past_state<I: QuantType, W: QuantType>(
    batch: usize,
    seq_len: usize,
    past_seq_len: usize,
    hidden_size: usize,
    head_number: usize,
    head_size: usize,
    is_weight_constant: bool,
    per_column: bool,
) {
    const CLOCK_SEED: u32 = 0;
    let mut random = RandomValueGenerator::new(CLOCK_SEED);
    let (input_min, input_max) = (I::MIN_I32, I::MAX_I32);
    let input_range = input_max - input_min;
    let weight_scale_zp_size = if per_column { 3 * hidden_size } else { 1 };
    let input_mean = (input_min + input_max) / 2 + 1;
    let input_zero_point = [I::clamp_from_i32(input_mean)];
    let input_count = batch * seq_len * hidden_size;
    let input_data: Vec<I> =
        gaussian_int(&mut random, input_count, input_mean, input_range / 6, (input_min, input_max));
    let weight_min = if W::MIN_I32 < 0 { i32::from(i8::MIN) / 2 } else { W::MIN_I32 };
    let weight_max = W::MAX_I32 / 2;
    let weight_range = weight_max - weight_min;
    let weight_zero_point: Vec<W> = (0..weight_scale_zp_size)
        .map(|_| uniform_int(&mut random, 1, weight_min, weight_max)[0])
        .collect();
    let weight_mean = (weight_min + weight_max) / 2 + 1;
    let weight_count = hidden_size * 3 * hidden_size;
    let weight_data: Vec<W> = gaussian_int(
        &mut random,
        weight_count,
        weight_mean,
        weight_range / 6,
        (weight_min, weight_max),
    );
    let bias_data = random.gaussian(3 * hidden_size, 0.0, 0.3);
    let input_scale = [0.005f32];
    let weight_scale = random.uniform(weight_scale_zp_size, -0.01, 0.01);
    let past_dims = [2, batch, head_number, past_seq_len, head_size];
    let past_data = random.gaussian(past_dims.iter().product(), 0.0, 0.3);
    // The reference: the dequantized input and weights through the float operator.
    let input_f: Vec<f32> = input_data
        .iter()
        .map(|&v| (v.to_i32() - input_zero_point[0].to_i32()) as f32 * input_scale[0])
        .collect();
    let columns = 3 * hidden_size;
    let weight_f: Vec<f32> = weight_data
        .iter()
        .enumerate()
        .map(|(i, &v)| {
            let c = if per_column { i % columns } else { 0 };
            (v.to_i32() - weight_zero_point[c].to_i32()) as f32 * weight_scale[c]
        })
        .collect();
    let (output, present) = reference_attention(&Reference {
        input: &input_f,
        weights: &weight_f,
        bias: &bias_data,
        batch_size: batch,
        sequence_length: seq_len,
        hidden_size,
        num_heads: head_number,
        mask: ReferenceMask::None,
        past: Some((&past_data, past_seq_len)),
        unidirectional: true,
    });
    let mut test = OpTester::with_domain("QAttention", 1, ONNX_DOMAIN_CONTRIB);
    test.add_attribute_int("num_heads", head_number as i64);
    test.add_attribute_int("unidirectional", 1);
    test.add_input::<I>(&[batch, seq_len, hidden_size], &input_data);
    test.add_input_initializer::<W>(&[hidden_size, columns], &weight_data, is_weight_constant);
    test.add_input::<f32>(&[columns], &bias_data);
    test.add_input::<f32>(&[1], &input_scale);
    test.add_input::<f32>(&[weight_scale_zp_size], &weight_scale);
    test.add_optional_input_edge::<i32>();
    test.add_input::<I>(&[1], &input_zero_point);
    test.add_input::<W>(&[weight_scale_zp_size], &weight_zero_point);
    test.add_input::<f32>(&past_dims, &past_data);
    test.add_output::<f32>(&[batch, seq_len, hidden_size], &output);
    test.add_output::<f32>(&[2, batch, head_number, past_seq_len + seq_len, head_size], &present);
    test.set_output_abs_err(0.0002);
    test.run();
}

// QAttentionTest.QAttentionPastState_u8u8
#[test]
fn q_attention_past_state_u8u8() {
    for (hidden, heads, head_size) in past_state_sizes() {
        for (constant, per_column) in [(false, false), (true, false), (false, true), (true, true)] {
            test_quantized_attention_past_state::<u8, u8>(
                2, 5, 15, hidden, heads, head_size, constant, per_column,
            );
        }
    }
}

/// The hidden size, heads and head size of the past-state tests: the original's 768 of 12 heads of 64; under Miri,
/// where those ran for hours, 64 of 2 heads of 32, with the same batch, sequence and past. A native run checks both.
fn past_state_sizes() -> Vec<(usize, usize, usize)> {
    crate::tests::miri_sample::both((768, 12, 64), (64, 2, 32))
}

// QAttentionTest.QAttentionPastState_u8s8
#[test]
fn q_attention_past_state_u8s8() {
    for (hidden, heads, head_size) in past_state_sizes() {
        for (constant, per_column) in [(false, false), (true, false), (false, true), (true, true)] {
            test_quantized_attention_past_state::<u8, i8>(
                2, 5, 15, hidden, heads, head_size, constant, per_column,
            );
        }
    }
}

// QAttentionTest.QAttentionPrunedModel
#[test]
fn q_attention_pruned_model() {
    let input: [f32; 24] = [
        0.5, 0.2, 0.3, -0.6, 0.0, 1.0, 0.8, -0.5, 0.0, 1.0, 2.0, 3.0, 0.8, -0.5, 0.0, 1.0, 4.0,
        5.0, 0.5, 0.2, 0.3, -0.6, 6.0, 7.0,
    ];
    let mut weight = WEIGHT_DATA.to_vec();
    weight.extend_from_slice(&[
        0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8, 0.9, 1.0, 1.1, 1.2, 1.2, 1.1, 1.0, 0.9, 0.8, 0.7,
        0.6, 0.5, 0.4, 0.3, 0.2, 0.1,
    ]);
    let output: [f32; 16] = [
        11.689527, 2.769937, 7.05, 8.35, 11.69, 2.77, 7.05, 8.35, 14.276558, 5.374159, 9.65, 10.95,
        14.289073, 5.370287, 9.65, 10.95,
    ];
    run_q_attention_all(
        &QAttentionData {
            input: &input,
            weight: &weight,
            output: &output,
            batch_size: 2,
            ..batch1(&[])
        },
        6,
    );
}

// QAttentionTest.SharedPrepackedWeights: the sharing of pre-packed weights between sessions is the original
// session's; here the weight is packed when the kernel is built, and the test checks that it was and that the run
// gives the expected output.
#[test]
fn shared_prepacked_weights() {
    let params = QParams { scale: 0.1f32, zero_point: 128u8 };
    let mut tester = OpTester::with_domain("QAttention", 1, ONNX_DOMAIN_CONTRIB);
    tester.add_attribute_int("num_heads", 2);
    tester.add_input::<u8>(&[1, 2, 4], &quantize_test_vector(&INPUT_DATA, params));
    tester.add_input_initializer::<u8>(&[4, 12], &quantize_test_vector(&WEIGHT_DATA, params), true);
    tester.add_input::<f32>(&[12], &BIAS_DATA);
    tester.add_input::<f32>(&[1], &[0.1]);
    tester.add_input::<f32>(&[1], &[0.1]);
    tester.add_output::<f32>(&[1, 2, 4], &OUTPUT_DATA);
    tester.add_input::<i32>(&[1], &[2]);
    tester.add_input::<u8>(&[1], &[128]);
    tester.add_input::<u8>(&[1], &[128]);
    tester.set_pre_pack(true);
    tester.run();
    assert_eq!(tester.pre_packed_weights(), 1);
}
