// Origin: cf4468c6245a27e77775ff146b5dd3fb712513ac4a2bcd0b27b497fcf6f891d1
//! The tests of Attention of the original's own domain (026 T261), translated from the original's
//! `test/contrib_ops/attention_op_test.cc`: those that run on its CPU provider. Each data test runs twice, as the
//! original's `RunAttentionTest` runs it: with the weights as an input of the graph and as a weight of the graph, which
//! the kernel reorders before the run.
//!
//! The original's tests that do not run on its CPU provider stay out: those of 16-bit floats
//! (`AttentionBatch1_Float16`, `Causal_EmptyPastState`, `Attention_NoMask_Fp16` and the disabled
//! `Attention_Mask1D_Fp16_B2_FusedNoPadding`), those that turn the CPU off (`Attention4DMask`, whose mask the CPU
//! kernel does not take, `AttentionWithNeoXRotaryEmbedding`, and the four `_SharedPastPresent` ones, whose shared
//! buffer of the past the CPU kernel does not take), and `CudnnFlashAttentionWithKeySequenceLengthMask`, which checks
//! the choice of a GPU kernel. `AttentionPastState_dynamic` and the two tests of `RunModelWithRandomInput` compare the
//! kernel with the outputs of a reference model of the original's test data; here the reference is the operator's
//! definition computed in `f64` on the same inputs, with the original's tolerances. `SharedPrepackedWeights` checks
//! that two runs reorder the same number of weights: the executor has no reordered weights shared between models.

use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::tests::miri_sample::size;
use crate::tests::support::{OpTester, RandomValueGenerator};

const ATTENTION: &str = "Attention";
const CONTRIB_VERSION: i64 = 1;
/// The `mask_filter_value` of the original's tests, and the attribute's default.
const MASK_FILTER_VALUE: f32 = -10000.0;
/// The absolute and relative tolerance of the float tests of `RunAttentionTest`.
const TOLERANCE: f64 = 0.001;

/// The original's `AttentionMaskType`, as the tests give the shape of `mask_index`.
#[derive(Clone, Copy, Default)]
enum MaskType {
    #[default]
    Mask1dKeySeqLen,
    Mask1dEndStart,
    Mask2dKeyPadding,
    Mask2dDummy,
    Mask3dAttention,
}

/// The arguments of the original's `RunAttentionTest`, with its defaults.
#[derive(Default)]
struct Args<'a> {
    input_data: &'a [f32],
    weights_data: &'a [f32],
    bias_data: &'a [f32],
    mask_index_data: &'a [i32],
    output_data: &'a [f32],
    batch_size: usize,
    sequence_length: usize,
    hidden_size: usize,
    number_of_heads: usize,
    use_float16: bool,
    is_unidirectional: bool,
    use_past_state: bool,
    past_sequence_length: usize,
    past_data: Option<&'a [f32]>,
    present_data: Option<&'a [f32]>,
    mask_type: MaskType,
    input_hidden_size: usize,
    max_sequence_length: usize,
    disable_cpu: bool,
    disable_cuda: bool,
    disable_dml: bool,
    disable_webgpu: bool,
    qkv_sizes: &'a [i32],
    attention_bias_data: &'a [f32],
    kv_sequence_length: usize,
    past_present_share_buffer: bool,
    use_scale: bool,
    do_neox_rotary: bool,
}

/// The original's `RunAttentionTest` on the CPU, the weights as a weight of the graph when `is_weights_constant`.
fn run_one(a: &Args<'_>, is_weights_constant: bool) {
    assert!(
        !a.use_float16 && !a.disable_cpu && !a.do_neox_rotary && !a.past_present_share_buffer,
        "a test the original does not run on its CPU provider"
    );
    let _ = (a.disable_cuda, a.disable_dml, a.disable_webgpu, a.max_sequence_length);
    let input_hidden_size =
        if a.input_hidden_size == 0 { a.hidden_size } else { a.input_hidden_size };
    let kv_sequence_length =
        if a.kv_sequence_length == 0 { a.sequence_length } else { a.kv_sequence_length };
    let (b, s, n) = (a.batch_size, a.sequence_length, a.number_of_heads);
    let head_size = a.hidden_size / n;

    let mut tester = OpTester::with_domain(ATTENTION, CONTRIB_VERSION, ONNX_DOMAIN_CONTRIB);
    tester.add_attribute_int("num_heads", n as i64);
    tester.add_attribute_int("unidirectional", i64::from(a.is_unidirectional));
    tester.add_attribute_int("past_present_share_buffer", 0);
    tester.add_attribute_float("mask_filter_value", MASK_FILTER_VALUE);
    if a.use_scale {
        tester.add_attribute_float("scale", 1.0 / (head_size as f32).sqrt());
    }
    let (qkv_hidden_size_sum, v_hidden_size) = if a.qkv_sizes.is_empty() {
        (3 * a.hidden_size, a.hidden_size)
    } else {
        let sizes: Vec<i64> = a.qkv_sizes.iter().map(|&v| i64::from(v)).collect();
        tester.add_attribute_ints("qkv_hidden_sizes", &sizes);
        (sizes.iter().sum::<i64>() as usize, a.qkv_sizes[2] as usize)
    };
    let total_sequence_length = a.past_sequence_length + kv_sequence_length;

    tester.add_input::<f32>(&[b, s, input_hidden_size], a.input_data);
    tester.add_input_initializer::<f32>(
        &[input_hidden_size, qkv_hidden_size_sum],
        a.weights_data,
        is_weights_constant,
    );
    if a.bias_data.is_empty() {
        tester.add_optional_input_edge::<f32>();
    } else {
        tester.add_input::<f32>(&[qkv_hidden_size_sum], a.bias_data);
    }
    tester.add_output::<f32>(&[b, s, v_hidden_size], a.output_data);

    let mask_index_dims: Vec<usize> = match a.mask_type {
        MaskType::Mask1dKeySeqLen => vec![b],
        MaskType::Mask1dEndStart => vec![2 * b],
        MaskType::Mask2dKeyPadding => vec![b, total_sequence_length],
        MaskType::Mask2dDummy => vec![b, 1],
        MaskType::Mask3dAttention => vec![b, s, total_sequence_length],
    };
    if a.mask_index_data.is_empty() {
        tester.add_optional_input_edge::<i32>();
    } else {
        tester.add_input::<i32>(&mask_index_dims, a.mask_index_data);
    }

    if a.use_past_state {
        if a.past_sequence_length > 0 {
            let past = a.past_data.expect("past of the test");
            tester.add_input::<f32>(&[2, b, n, a.past_sequence_length, head_size], past);
        }
        let present = a.present_data.expect("present of the test");
        tester.add_output::<f32>(&[2, b, n, total_sequence_length, head_size], present);
    } else {
        tester.add_optional_input_edge::<f32>();
    }

    if a.attention_bias_data.is_empty() {
        tester.add_optional_input_edge::<f32>();
    } else {
        tester.add_input::<f32>(&[b, n, s, s], a.attention_bias_data);
    }
    tester.add_optional_input_edge::<i32>();
    tester.set_output_abs_err(TOLERANCE).set_output_rel_err(TOLERANCE);
    tester.run();
}

/// The original's `RunAttentionTest` that runs both forms of the weights.
fn run_attention_test(a: &Args<'_>) {
    run_one(a, false);
    run_one(a, true);
}

/// The mask of the reference: none, the length of each batch's keys (1D), or a 0/1 mask of the keys (2D).
pub(crate) enum ReferenceMask<'a> {
    None,
    KeyLength(&'a [i32]),
    KeyPadding(&'a [i32]),
}

/// The inputs of the reference.
pub(crate) struct Reference<'a> {
    pub(crate) input: &'a [f32],
    pub(crate) weights: &'a [f32],
    pub(crate) bias: &'a [f32],
    pub(crate) batch_size: usize,
    pub(crate) sequence_length: usize,
    pub(crate) hidden_size: usize,
    pub(crate) num_heads: usize,
    pub(crate) mask: ReferenceMask<'a>,
    /// The past state `(2, B, N, P, H)` and its `P`.
    pub(crate) past: Option<(&'a [f32], usize)>,
    pub(crate) unidirectional: bool,
}

/// The operator's definition in `f64`: the output `(B, S, D)` and the present state `(2, B, N, P + S, H)`.
pub(crate) fn reference_attention(r: &Reference<'_>) -> (Vec<f32>, Vec<f32>) {
    let (b, s, d, n) = (r.batch_size, r.sequence_length, r.hidden_size, r.num_heads);
    let h = d / n;
    let p = r.past.map_or(0, |(_, p)| p);
    let t = p + s;
    let project = |bi: usize, si: usize, col: usize| -> f64 {
        let row = &r.input[(bi * s + si) * d..(bi * s + si + 1) * d];
        let acc: f64 = row
            .iter()
            .enumerate()
            .map(|(k, &x)| f64::from(x) * f64::from(r.weights[k * 3 * d + col]))
            .sum();
        acc + f64::from(r.bias[col])
    };
    // present[(which, b, n, t, h)]
    let mut present = vec![0.0f64; 2 * b * n * t * h];
    let index = |which: usize, bi: usize, ni: usize, ti: usize, hi: usize| {
        (((which * b + bi) * n + ni) * t + ti) * h + hi
    };
    for bi in 0..b {
        for ni in 0..n {
            for ti in 0..t {
                for hi in 0..h {
                    for which in 0..2 {
                        present[index(which, bi, ni, ti, hi)] = if ti < p {
                            let (past, _) = r.past.expect("past of the reference");
                            f64::from(past[(((which * b + bi) * n + ni) * p + ti) * h + hi])
                        } else {
                            project(bi, ti - p, (which + 1) * d + ni * h + hi)
                        };
                    }
                }
            }
        }
    }
    let scale = 1.0 / (h as f64).sqrt();
    let mut output = vec![0.0f32; b * s * d];
    for bi in 0..b {
        for ni in 0..n {
            for si in 0..s {
                let q: Vec<f64> = (0..h).map(|hi| project(bi, si, ni * h + hi)).collect();
                let mut scores: Vec<f64> = (0..t)
                    .map(|ti| {
                        let k = (0..h).map(|hi| q[hi] * present[index(0, bi, ni, ti, hi)]);
                        k.sum::<f64>() * scale
                    })
                    .collect();
                for (ti, score) in scores.iter_mut().enumerate() {
                    let masked = match r.mask {
                        ReferenceMask::None => false,
                        ReferenceMask::KeyLength(m) => ti >= m[bi].clamp(0, t as i32) as usize,
                        ReferenceMask::KeyPadding(m) => m[bi * t + ti] == 0,
                    };
                    if masked {
                        *score += f64::from(MASK_FILTER_VALUE);
                    }
                    if r.unidirectional && s > 1 && ti > p + si {
                        *score = f64::from(f32::MIN);
                    }
                }
                let max = scores.iter().copied().fold(f64::MIN, f64::max);
                let exps: Vec<f64> = scores.iter().map(|&v| (v - max).exp()).collect();
                let sum: f64 = exps.iter().sum();
                for hi in 0..h {
                    let v: f64 =
                        (0..t).map(|ti| exps[ti] / sum * present[index(1, bi, ni, ti, hi)]).sum();
                    output[(bi * s + si) * d + ni * h + hi] = v as f32;
                }
            }
        }
    }
    (output, present.iter().map(|&v| v as f32).collect())
}

/// Draws of a normal distribution of `mean` and `std_dev` from the original's uniform generator (Box and Muller), for
/// the original's `RandomValueGenerator::Gaussian`; the original draws them with a seed of the process.
fn gaussian(random: &mut RandomValueGenerator, count: usize, mean: f32, std_dev: f32) -> Vec<f32> {
    let uniform = random.uniform(count + count % 2, 0.0, 1.0);
    let mut out = Vec::with_capacity(count + 1);
    for pair in uniform.chunks(2) {
        let u1 = f64::from(pair[0]).max(f64::MIN_POSITIVE);
        let radius = (-2.0 * u1.ln()).sqrt();
        let angle = 2.0 * std::f64::consts::PI * f64::from(pair[1]);
        out.push(mean + std_dev * (radius * angle.cos()) as f32);
        out.push(mean + std_dev * (radius * angle.sin()) as f32);
    }
    out.truncate(count);
    out
}

// ContribOpAttentionTest.AttentionMaskIndexNegativeEndPosition
#[test]
fn attention_mask_index_negative_end_position() {
    let (batch_size, sequence_length, hidden_size, number_of_heads) = (2, 2, 4, 2);
    let input_data: Vec<f32> =
        vec![0.8, -0.5, 0.0, 1.0, 0.5, 0.2, 0.3, -0.6, 0.8, -0.5, 0.0, 1.0, 0.5, 0.2, 0.3, -0.6];
    let weight_data = weight_data_of_the_tests();
    let bias_data = bias_data_of_the_tests();
    let mask_index_data: Vec<i32> = vec![-10, -1];
    let mut tester = OpTester::with_domain(ATTENTION, CONTRIB_VERSION, ONNX_DOMAIN_CONTRIB);
    tester.add_attribute_int("num_heads", number_of_heads);
    tester.add_attribute_float("mask_filter_value", MASK_FILTER_VALUE);
    tester.add_input::<f32>(&[batch_size, sequence_length, hidden_size], &input_data);
    tester.add_input::<f32>(&[hidden_size, 3 * hidden_size], &weight_data);
    tester.add_input::<f32>(&[3 * hidden_size], &bias_data);
    tester.add_input::<i32>(&[batch_size], &mask_index_data);
    tester.add_optional_input_edge::<f32>();
    tester.add_optional_input_edge::<f32>();
    tester.add_optional_input_edge::<i32>();
    tester.add_output::<f32>(
        &[batch_size, sequence_length, hidden_size],
        &vec![0.0; batch_size * sequence_length * hidden_size],
    );
    tester.run_expect_failure("mask_index value");
}

/// The weights most of the original's tests share, `(4, 12)`.
fn weight_data_of_the_tests() -> Vec<f32> {
    vec![
        0.1, -0.2, 0.3, 1.0, 1.1, 0.3, 0.5, 0.2, 0.3, -0.6, 1.5, 2.0, 0.5, 0.1, 0.4, 1.6, 1.0, 2.0,
        0.4, 0.8, 0.9, 0.1, -1.3, 0.7, 0.3, 0.2, 4.0, 2.2, 1.6, 1.1, 0.7, 0.2, 0.4, 1.0, 1.2, 0.5,
        0.2, 0.1, 0.4, 1.6, 2.4, 3.3, 2.1, 4.2, 8.4, 0.0, 2.1, 3.2,
    ]
}

/// The bias most of the original's tests share, `(12)`.
fn bias_data_of_the_tests() -> Vec<f32> {
    vec![-0.5, 0.6, 1.2, 2.1, 0.5, 0.7, 0.2, 1.2, 0.5, 0.4, 0.3, 1.2]
}

// ContribOpAttentionTest.AttentionPastState_dynamic: the reference model of the original's test data is the operator's
// definition here, with the original's tolerance of 0.005.
#[test]
fn attention_past_state_dynamic() {
    const DYNAMIC_SEED: u32 = 0;
    let mut random = RandomValueGenerator::new(DYNAMIC_SEED);
    // Twelve heads of 64, two of four under Miri.
    let (b, s, d, n, p) = (2, 5, size(768, 8), size(12, 2), 15);
    let input_data = gaussian(&mut random, b * s * d, 0.0, 0.3);
    let weight_data = gaussian(&mut random, d * 3 * d, 0.0, 0.3);
    let bias_data = gaussian(&mut random, 3 * d, 0.0, 0.3);
    let past_data = gaussian(&mut random, 2 * b * n * p * (d / n), 0.0, 0.3);
    let (output, present) = reference_attention(&Reference {
        input: &input_data,
        weights: &weight_data,
        bias: &bias_data,
        batch_size: b,
        sequence_length: s,
        hidden_size: d,
        num_heads: n,
        mask: ReferenceMask::None,
        past: Some((&past_data, p)),
        unidirectional: true,
    });
    let mut test = OpTester::with_domain(ATTENTION, CONTRIB_VERSION, ONNX_DOMAIN_CONTRIB);
    test.add_attribute_int("num_heads", n as i64);
    test.add_attribute_int("unidirectional", 1);
    test.add_input::<f32>(&[b, s, d], &input_data);
    test.add_input::<f32>(&[d, 3 * d], &weight_data);
    test.add_input::<f32>(&[3 * d], &bias_data);
    test.add_optional_input_edge::<i32>();
    test.add_input::<f32>(&[2, b, n, p, d / n], &past_data);
    test.add_output::<f32>(&[b, s, d], &output);
    test.add_output::<f32>(&[2, b, n, p + s, d / n], &present);
    test.set_output_abs_err(0.005);
    test.run();
}

/// The original's `RunModelWithRandomInput` on the CPU, in float: the reference model is the operator's definition.
fn run_model_with_random_input(
    batch_size: usize,
    sequence_length: usize,
    mask_index_dims: &[usize],
    mask_index_data: &[i32],
) {
    const CPU_THRESHOLD: f64 = 0.002;
    // Twelve heads of 64, two of four under Miri.
    let (hidden_size, num_heads) = (size(768, 8), size(12, 2));
    let mut random = RandomValueGenerator::new(234);
    let batch_input_data = random.uniform(sequence_length * hidden_size, -1.0, 1.0);
    let input_data: Vec<f32> = batch_input_data.repeat(batch_size);
    let weight_data = random.uniform(hidden_size * 3 * hidden_size, -1.0, 1.0);
    let bias_data = random.uniform(3 * hidden_size, -1.0, 1.0);
    let mask = if mask_index_dims.len() == 1 {
        ReferenceMask::KeyLength(mask_index_data)
    } else {
        ReferenceMask::KeyPadding(mask_index_data)
    };
    let (output, _) = reference_attention(&Reference {
        input: &input_data,
        weights: &weight_data,
        bias: &bias_data,
        batch_size,
        sequence_length,
        hidden_size,
        num_heads,
        mask,
        past: None,
        unidirectional: false,
    });
    let mut test = OpTester::with_domain(ATTENTION, CONTRIB_VERSION, ONNX_DOMAIN_CONTRIB);
    test.add_attribute_int("num_heads", num_heads as i64);
    test.add_input::<f32>(&[batch_size, sequence_length, hidden_size], &input_data);
    test.add_input::<f32>(&[hidden_size, 3 * hidden_size], &weight_data);
    test.add_input::<f32>(&[3 * hidden_size], &bias_data);
    test.add_input::<i32>(mask_index_dims, mask_index_data);
    test.add_output::<f32>(&[batch_size, sequence_length, hidden_size], &output);
    test.set_output_abs_err(CPU_THRESHOLD);
    test.run();
}

// ContribOpAttentionTest.Attention_Mask2D_Fp32_B2_S32
#[test]
fn attention_mask_2d_fp32_b2_s32() {
    // A sequence of 32, of 8 under Miri.
    let (batch_size, sequence_length) = (2, size(32, 8));
    let mask_index_data: Vec<i32> = (0..batch_size)
        .flat_map(|i| {
            (0..sequence_length).map(move |j| i32::from(i == 0 || j < sequence_length / 2))
        })
        .collect();
    run_model_with_random_input(
        batch_size,
        sequence_length,
        &[batch_size, sequence_length],
        &mask_index_data,
    );
}

// ContribOpAttentionTest.Attention_Mask1D_Fp32_B2_S64
#[test]
fn attention_mask_1d_fp32_b2_s64() {
    // A sequence of 64, of 8 under Miri.
    let (batch_size, sequence_length): (usize, i32) = (2, size(64, 8) as i32);
    let mask_index_data: Vec<i32> = (0..batch_size)
        .map(|i| if i == 0 { sequence_length } else { sequence_length / 2 })
        .collect();
    run_model_with_random_input(
        batch_size,
        sequence_length as usize,
        &[batch_size],
        &mask_index_data,
    );
}

/// The node of the original's pre-pack tests: two heads, the given hidden sizes and weights of `(4, columns)`.
fn pre_pack_tester(qkv_hidden_sizes: &[i64], columns: usize) -> OpTester {
    let mut tester = OpTester::with_domain(ATTENTION, CONTRIB_VERSION, ONNX_DOMAIN_CONTRIB);
    tester.add_attribute_int("num_heads", 2);
    tester.add_attribute_ints("qkv_hidden_sizes", qkv_hidden_sizes);
    tester.add_input::<f32>(&[1, 1, 4], &[0.0; 4]);
    tester.add_input_initializer::<f32>(&[4, columns], &vec![0.0; 4 * columns], true);
    tester.add_input::<f32>(&[columns], &vec![0.0; columns]);
    tester.add_optional_input_edge::<i32>();
    tester.add_optional_input_edge::<f32>();
    tester.add_optional_input_edge::<f32>();
    tester.add_optional_input_edge::<i32>();
    tester.add_output::<f32>(&[1, 1, 8], &[0.0; 8]);
    tester
}

// ContribOpAttentionTest.PrePackRejectsQkvHiddenSizeMismatch
#[test]
fn pre_pack_rejects_qkv_hidden_size_mismatch() {
    pre_pack_tester(&[8, 8, 8], 12).run_expect_failure(
        "Input 'weights' dimension 1 should have same length as sum of Q/K/V hidden sizes",
    );
}

// ContribOpAttentionTest.PrePackRejectsNonpositiveQkvHiddenSize
#[test]
fn pre_pack_rejects_nonpositive_qkv_hidden_size() {
    pre_pack_tester(&[8, 0, 8], 16)
        .run_expect_failure("qkv_hidden_sizes values should be positive");
}

// ContribOpAttentionTest.SharedPrepackedWeights: each run of the model reorders the same number of weights.
#[test]
fn shared_prepacked_weights() {
    let (batch_size, sequence_length, hidden_size, number_of_heads) = (2, 2, 4, 2);
    let input_data: Vec<f32> =
        vec![0.5, 0.2, 0.3, -0.6, 0.8, -0.5, 0.0, 1.0, 0.8, -0.5, 0.0, 1.0, 0.5, 0.2, 0.3, -0.6];
    let weight_data = weight_data_of_the_tests();
    let bias_data = bias_data_of_the_tests();
    let mask_index_data: Vec<i32> = vec![0, 0, 2, 2];
    let output_data: Vec<f32> = vec![
        3.967_245_3,
        0.073_248_41,
        4.25,
        5.65,
        3.149_847,
        0.108_425_96,
        4.25,
        5.65,
        3.149_847,
        0.108_425_96,
        4.25,
        5.65,
        3.967_245_3,
        0.073_248_41,
        4.25,
        5.65,
    ];
    let session = || {
        let mut tester = OpTester::with_domain(ATTENTION, CONTRIB_VERSION, ONNX_DOMAIN_CONTRIB);
        tester.add_attribute_int("num_heads", number_of_heads);
        tester.add_attribute_int("unidirectional", 0);
        tester.add_attribute_float("mask_filter_value", MASK_FILTER_VALUE);
        tester.add_input::<f32>(&[batch_size, sequence_length, hidden_size], &input_data);
        tester.add_input_initializer::<f32>(&[hidden_size, 3 * hidden_size], &weight_data, true);
        tester.add_input::<f32>(&[3 * hidden_size], &bias_data);
        tester.add_input::<i32>(&[2 * batch_size], &mask_index_data);
        tester.add_output::<f32>(&[batch_size, sequence_length, hidden_size], &output_data);
        tester.run();
        tester.pre_packed_weights()
    };
    let session_1 = session();
    let session_2 = session();
    assert_eq!(session_1, session_2);
}

// ContribOpAttentionTest.AttentionBatch1
#[test]
fn attention_batch_1() {
    let input_data: Vec<f32> = vec![0.8, -0.5, 0.0, 1., 0.5, 0.2, 0.3, -0.6];
    let weight_data: Vec<f32> = vec![
        0.1, -0.2, 0.3, 1.0, 1.1, 0.3, 0.5, 0.2, 0.3, -0.6, 1.5, 2.0, 0.5, 0.1, 0.4, 1.6, 1.0, 2.0,
        0.4, 0.8, 0.9, 0.1, -1.3, 0.7, 0.3, 0.2, 4.0, 2.2, 1.6, 1.1, 0.7, 0.2, 0.4, 1.0, 1.2, 0.5,
        0.2, 0.1, 0.4, 1.6, 2.4, 3.3, 2.1, 4.2, 8.4, 0.0, 2.1, 3.2,
    ];
    let bias_data: Vec<f32> = vec![-0.5, 0.6, 1.2, 2.1, 0.5, 0.7, 0.2, 1.2, 0.5, 0.4, 0.3, 1.2];
    let mask_index_data: Vec<i32> = vec![2];
    let output_data: Vec<f32> =
        vec![3.1495984, 0.10843669, 4.25, 5.6499996, 3.969679, 0.073143676, 4.2499995, 5.649999];
    let batch_size = 1;
    let sequence_length = 2;
    let hidden_size = 4;
    let number_of_heads = 2;
    run_attention_test(&Args {
        input_data: &input_data,
        weights_data: &weight_data,
        bias_data: &bias_data,
        mask_index_data: &mask_index_data,
        output_data: &output_data,
        batch_size,
        sequence_length,
        hidden_size,
        number_of_heads,
        ..Args::default()
    });
}

// ContribOpAttentionTest.AttentionBatch1WithQKVAttr1
#[test]
fn attention_batch_1_with_qkv_attr_1() {
    let input_data: Vec<f32> = vec![0.8, -0.5, 0.0, 1., 0.5, 0.2, 0.3, -0.6];
    let qkv_sizes: Vec<i32> = vec![6, 6, 4];
    let weight_data: Vec<f32> = vec![
        0.1, -0.2, 0.3, 1.0, 1.1, 0.3, 0.5, 0.2, 0.3, -0.6, 1.5, 2.0, 0.5, 0.1, 0.4, 1.6, 1.0, 2.0,
        0.4, 0.8, 0.9, 0.1, -1.3, 0.7, 0.3, 0.2, 4.0, 2.2, 1.6, 1.1, 0.7, 0.2, 0.4, 1.0, 1.2, 0.5,
        0.2, 0.1, 0.4, 1.6, 2.4, 3.3, 2.1, 4.2, 8.4, 0.0, 2.1, 3.2, 0.3, 0.2, 4.0, 2.2, 2.4, 3.3,
        2.1, 4.2, 0.5, 0.1, 0.4, 1.6, 0.4, 0.8, 0.9, 0.1,
    ];
    let bias_data: Vec<f32> =
        vec![-0.5, 0.6, 1.2, 2.1, 0.5, 0.7, 0.2, 1.2, 0.5, 0.4, 0.3, 1.2, 0.5, 0.7, 0.2, 1.2];
    let mask_index_data: Vec<i32> = vec![2];
    let output_data: Vec<f32> = vec![
        3.1967618, 0.51903456, 0.6305154, 2.9394615, 0.6533218, 1.0009495, 0.74175024, 2.8231702,
    ];
    let batch_size = 1;
    let sequence_length = 2;
    let hidden_size = 4;
    let number_of_heads = 2;
    run_attention_test(&Args {
        input_data: &input_data,
        weights_data: &weight_data,
        bias_data: &bias_data,
        mask_index_data: &mask_index_data,
        output_data: &output_data,
        batch_size,
        sequence_length,
        hidden_size,
        number_of_heads,
        use_float16: false,
        is_unidirectional: false,
        use_past_state: false,
        past_sequence_length: 0,
        past_data: None,
        present_data: None,
        mask_type: MaskType::Mask1dKeySeqLen,
        input_hidden_size: 0,
        max_sequence_length: 0,
        disable_cpu: false,
        disable_cuda: false,
        disable_dml: false,
        disable_webgpu: false,
        qkv_sizes: &qkv_sizes,
        ..Args::default()
    });
}

// ContribOpAttentionTest.AttentionBatch1WithQKVAttr2
#[test]
fn attention_batch_1_with_qkv_attr_2() {
    let input_data: Vec<f32> = vec![
        -0.031707365,
        0.053643607,
        0.057394292,
        -0.019800574,
        0.07546645,
        -0.0034214978,
        0.012995008,
        -0.01958751,
    ];
    let qkv_sizes: Vec<i32> = vec![6, 6, 2];
    let weight_data: Vec<f32> = vec![
        0.1, -0.2, 0.3, 1.0, 1.1, 0.3, 0.5, 0.2, 0.3, -0.6, 1.5, 2.0, 0.5, 0.1, 0.4, 1.6, 1.0, 2.0,
        0.4, 0.8, 0.9, 0.1, -1.3, 0.7, 0.3, 0.2, 4.0, 2.2, 1.6, 1.1, 0.7, 0.2, 0.4, 1.0, 1.2, 0.5,
        0.2, 0.1, 0.4, 1.6, 2.4, 3.3, 2.1, 4.2, 8.4, 0.0, 2.1, 3.2, 0.3, 0.2, 4.0, 2.2, 2.4, 3.3,
        2.1, 4.2,
    ];
    let bias_data: Vec<f32> =
        vec![-0.5, 0.6, 1.2, 2.1, 0.5, 0.7, 0.2, 1.2, 0.5, 0.4, 0.3, 1.2, 0.5, 0.7];
    let mask_index_data: Vec<i32> = vec![2];
    let output_data: Vec<f32> = vec![0.64932525, 0.7939072, 0.6493285, 0.79375863];
    let batch_size = 1;
    let sequence_length = 2;
    let hidden_size = 4;
    let number_of_heads = 2;
    run_attention_test(&Args {
        input_data: &input_data,
        weights_data: &weight_data,
        bias_data: &bias_data,
        mask_index_data: &mask_index_data,
        output_data: &output_data,
        batch_size,
        sequence_length,
        hidden_size,
        number_of_heads,
        use_float16: false,
        is_unidirectional: false,
        use_past_state: false,
        past_sequence_length: 0,
        past_data: None,
        present_data: None,
        mask_type: MaskType::Mask1dKeySeqLen,
        input_hidden_size: 0,
        max_sequence_length: 0,
        disable_cpu: false,
        disable_cuda: false,
        disable_dml: false,
        disable_webgpu: false,
        qkv_sizes: &qkv_sizes,
        ..Args::default()
    });
}

// ContribOpAttentionTest.AttentionBatch1AttentionBias
#[test]
fn attention_batch_1_attention_bias() {
    let input_data: Vec<f32> = vec![0.8, -0.5, 0.0, 1., 0.5, 0.2, 0.3, -0.6];
    let qkv_sizes: Vec<i32> = vec![];
    let weight_data: Vec<f32> = vec![
        0.1, -0.2, 0.3, 1.0, 1.1, 0.3, 0.5, 0.2, 0.3, -0.6, 1.5, 2.0, 0.5, 0.1, 0.4, 1.6, 1.0, 2.0,
        0.4, 0.8, 0.9, 0.1, -1.3, 0.7, 0.3, 0.2, 4.0, 2.2, 1.6, 1.1, 0.7, 0.2, 0.4, 1.0, 1.2, 0.5,
        0.2, 0.1, 0.4, 1.6, 2.4, 3.3, 2.1, 4.2, 8.4, 0.0, 2.1, 3.2,
    ];
    let bias_data: Vec<f32> = vec![-0.5, 0.6, 1.2, 2.1, 0.5, 0.7, 0.2, 1.2, 0.5, 0.4, 0.3, 1.2];
    let mask_index_data: Vec<i32> = vec![2];
    let attention_bias: Vec<f32> = vec![0.2, -0.1, 0.4, 2.5, 1.6, -1.1, 0.4, -2.5];
    let output_data: Vec<f32> =
        vec![4.0660143, 0.068997815, 4.25, 5.6499996, -1.8799559, 0.32488856, 4.25, 5.6499996];
    let batch_size = 1;
    let sequence_length = 2;
    let hidden_size = 4;
    let number_of_heads = 2;
    let disable_cpu = false;
    let disable_cuda = false;
    let disable_dml = false;
    run_attention_test(&Args {
        input_data: &input_data,
        weights_data: &weight_data,
        bias_data: &bias_data,
        mask_index_data: &mask_index_data,
        output_data: &output_data,
        batch_size,
        sequence_length,
        hidden_size,
        number_of_heads,
        use_float16: false,
        is_unidirectional: false,
        use_past_state: false,
        past_sequence_length: 0,
        past_data: None,
        present_data: None,
        mask_type: MaskType::Mask1dKeySeqLen,
        input_hidden_size: 0,
        max_sequence_length: 0,
        disable_cpu,
        disable_cuda,
        disable_dml,
        disable_webgpu: false,
        qkv_sizes: &qkv_sizes,
        attention_bias_data: &attention_bias,
        ..Args::default()
    });
}

// ContribOpAttentionTest.AttentionBatch2AttentionBias
#[test]
fn attention_batch_2_attention_bias() {
    let input_data: Vec<f32> =
        vec![0.8, -0.5, 0.0, 1., 0.5, 0.2, 0.3, -0.6, 0.8, -0.5, 0.0, 1., 0.5, 0.2, 0.3, -0.6];
    let qkv_sizes: Vec<i32> = vec![];
    let weight_data: Vec<f32> = vec![
        0.1, -0.2, 0.3, 1.0, 1.1, 0.3, 0.5, 0.2, 0.3, -0.6, 1.5, 2.0, 0.5, 0.1, 0.4, 1.6, 1.0, 2.0,
        0.4, 0.8, 0.9, 0.1, -1.3, 0.7, 0.3, 0.2, 4.0, 2.2, 1.6, 1.1, 0.7, 0.2, 0.4, 1.0, 1.2, 0.5,
        0.2, 0.1, 0.4, 1.6, 2.4, 3.3, 2.1, 4.2, 8.4, 0.0, 2.1, 3.2,
    ];
    let bias_data: Vec<f32> = vec![-0.5, 0.6, 1.2, 2.1, 0.5, 0.7, 0.2, 1.2, 0.5, 0.4, 0.3, 1.2];
    let mask_index_data: Vec<i32> = vec![2, 2];
    let attention_bias: Vec<f32> =
        vec![0.2, -0.1, 0.4, 2.5, 1.6, -1.1, 0.4, -2.5, 0.2, -0.1, 0.4, 2.5, 1.6, -1.1, 0.4, -2.5];
    let output_data: Vec<f32> = vec![
        4.0660143,
        0.068997815,
        4.25,
        5.6499996,
        -1.8799559,
        0.32488856,
        4.25,
        5.6499996,
        4.0660143,
        0.068997815,
        4.25,
        5.6499996,
        -1.8799559,
        0.32488856,
        4.25,
        5.6499996,
    ];
    let batch_size = 2;
    let sequence_length = 2;
    let hidden_size = 4;
    let number_of_heads = 2;
    let disable_cpu = false;
    let disable_cuda = false;
    let disable_dml = false;
    run_attention_test(&Args {
        input_data: &input_data,
        weights_data: &weight_data,
        bias_data: &bias_data,
        mask_index_data: &mask_index_data,
        output_data: &output_data,
        batch_size,
        sequence_length,
        hidden_size,
        number_of_heads,
        use_float16: false,
        is_unidirectional: false,
        use_past_state: false,
        past_sequence_length: 0,
        past_data: None,
        present_data: None,
        mask_type: MaskType::Mask1dKeySeqLen,
        input_hidden_size: 0,
        max_sequence_length: 0,
        disable_cpu,
        disable_cuda,
        disable_dml,
        disable_webgpu: false,
        qkv_sizes: &qkv_sizes,
        attention_bias_data: &attention_bias,
        ..Args::default()
    });
}

// ContribOpAttentionTest.AttentionBatch2
#[test]
fn attention_batch_2() {
    let input_data: Vec<f32> =
        vec![0.8, -0.5, 0.0, 1., 0.5, 0.2, 0.3, -0.6, 0.8, -0.5, 0.0, 1., 0.5, 0.2, 0.3, -0.6];
    let weight_data: Vec<f32> = vec![
        0.1, -0.2, 0.3, 1.0, 1.1, 0.3, 0.5, 0.2, 0.3, -0.6, 1.5, 2.0, 0.5, 0.1, 0.4, 1.6, 1.0, 2.0,
        0.4, 0.8, 0.9, 0.1, -1.3, 0.7, 0.3, 0.2, 4.0, 2.2, 1.6, 1.1, 0.7, 0.2, 0.4, 1.0, 1.2, 0.5,
        0.2, 0.1, 0.4, 1.6, 2.4, 3.3, 2.1, 4.2, 8.4, 0.0, 2.1, 3.2,
    ];
    let bias_data: Vec<f32> = vec![-0.5, 0.6, 1.2, 2.1, 0.5, 0.7, 0.2, 1.2, 0.5, 0.4, 0.3, 1.2];
    let mask_index_data: Vec<i32> = vec![2, 2];
    let output_data: Vec<f32> = vec![
        3.1495984,
        0.10843669,
        4.25,
        5.6499996,
        3.969679,
        0.073143676,
        4.2499995,
        5.649999,
        3.1495984,
        0.10843669,
        4.25,
        5.6499996,
        3.969679,
        0.073143676,
        4.2499995,
        5.649999,
    ];
    let batch_size = 2;
    let sequence_length = 2;
    let hidden_size = 4;
    let number_of_heads = 2;
    run_attention_test(&Args {
        input_data: &input_data,
        weights_data: &weight_data,
        bias_data: &bias_data,
        mask_index_data: &mask_index_data,
        output_data: &output_data,
        batch_size,
        sequence_length,
        hidden_size,
        number_of_heads,
        ..Args::default()
    });
}

// ContribOpAttentionTest.AttentionMaskPartialSequence
#[test]
fn attention_mask_partial_sequence() {
    let input_data: Vec<f32> = vec![0.8, -0.5, 0.0, 1., 0.5, 0.2, 0.3, -0.6];
    let weight_data: Vec<f32> = vec![
        0.1, -0.2, 0.3, 1.0, 1.1, 0.3, 0.5, 0.2, 0.3, -0.6, 1.5, 2.0, 0.5, 0.1, 0.4, 1.6, 1.0, 2.0,
        0.4, 0.8, 0.9, 0.1, -1.3, 0.7, 0.3, 0.2, 4.0, 2.2, 1.6, 1.1, 0.7, 0.2, 0.4, 1.0, 1.2, 0.5,
        0.2, 0.1, 0.4, 1.6, 2.4, 3.3, 2.1, 4.2, 8.4, 0.0, 2.1, 3.2,
    ];
    let bias_data: Vec<f32> = vec![-0.5, 0.6, 1.2, 2.1, 0.5, 0.7, 0.2, 1.2, 0.5, 0.4, 0.3, 1.2];
    let mask_index_data: Vec<i32> = vec![1];
    let output_data: Vec<f32> =
        vec![8.69, -0.13000003, 4.25, 5.6499996, 8.69, -0.13000003, 4.2499995, 5.649999];
    let batch_size = 1;
    let sequence_length = 2;
    let hidden_size = 4;
    let number_of_heads = 2;
    run_attention_test(&Args {
        input_data: &input_data,
        weights_data: &weight_data,
        bias_data: &bias_data,
        mask_index_data: &mask_index_data,
        output_data: &output_data,
        batch_size,
        sequence_length,
        hidden_size,
        number_of_heads,
        ..Args::default()
    });
}

// ContribOpAttentionTest.AttentionMaskExceedSequence
#[test]
fn attention_mask_exceed_sequence() {
    let input_data: Vec<f32> = vec![0.8, -0.5, 0.0, 1., 0.5, 0.2, 0.3, -0.6];
    let weight_data: Vec<f32> = vec![
        0.1, -0.2, 0.3, 1.0, 1.1, 0.3, 0.5, 0.2, 0.3, -0.6, 1.5, 2.0, 0.5, 0.1, 0.4, 1.6, 1.0, 2.0,
        0.4, 0.8, 0.9, 0.1, -1.3, 0.7, 0.3, 0.2, 4.0, 2.2, 1.6, 1.1, 0.7, 0.2, 0.4, 1.0, 1.2, 0.5,
        0.2, 0.1, 0.4, 1.6, 2.4, 3.3, 2.1, 4.2, 8.4, 0.0, 2.1, 3.2,
    ];
    let bias_data: Vec<f32> = vec![-0.5, 0.6, 1.2, 2.1, 0.5, 0.7, 0.2, 1.2, 0.5, 0.4, 0.3, 1.2];
    let mask_index_data: Vec<i32> = vec![3];
    let output_data: Vec<f32> =
        vec![3.1495984, 0.10843669, 4.25, 5.6499996, 3.969679, 0.073143676, 4.2499995, 5.649999];
    let batch_size = 1;
    let sequence_length = 2;
    let hidden_size = 4;
    let number_of_heads = 2;
    run_attention_test(&Args {
        input_data: &input_data,
        weights_data: &weight_data,
        bias_data: &bias_data,
        mask_index_data: &mask_index_data,
        output_data: &output_data,
        batch_size,
        sequence_length,
        hidden_size,
        number_of_heads,
        ..Args::default()
    });
}

// ContribOpAttentionTest.AttentionNoMaskIndex
#[test]
fn attention_no_mask_index() {
    let input_data: Vec<f32> = vec![0.8, -0.5, 0.0, 1., 0.5, 0.2, 0.3, -0.6];
    let weight_data: Vec<f32> = vec![
        0.1, -0.2, 0.3, 1.0, 1.1, 0.3, 0.5, 0.2, 0.3, -0.6, 1.5, 2.0, 0.5, 0.1, 0.4, 1.6, 1.0, 2.0,
        0.4, 0.8, 0.9, 0.1, -1.3, 0.7, 0.3, 0.2, 4.0, 2.2, 1.6, 1.1, 0.7, 0.2, 0.4, 1.0, 1.2, 0.5,
        0.2, 0.1, 0.4, 1.6, 2.4, 3.3, 2.1, 4.2, 8.4, 0.0, 2.1, 3.2,
    ];
    let bias_data: Vec<f32> = vec![-0.5, 0.6, 1.2, 2.1, 0.5, 0.7, 0.2, 1.2, 0.5, 0.4, 0.3, 1.2];
    let mask_index_data: Vec<i32> = vec![];
    let output_data: Vec<f32> =
        vec![3.1495984, 0.10843669, 4.25, 5.6499996, 3.969679, 0.073143676, 4.2499995, 5.649999];
    let batch_size = 1;
    let sequence_length = 2;
    let hidden_size = 4;
    let number_of_heads = 2;
    run_attention_test(&Args {
        input_data: &input_data,
        weights_data: &weight_data,
        bias_data: &bias_data,
        mask_index_data: &mask_index_data,
        output_data: &output_data,
        batch_size,
        sequence_length,
        hidden_size,
        number_of_heads,
        ..Args::default()
    });
}

// ContribOpAttentionTest.AttentionUnidirectional
#[test]
fn attention_unidirectional() {
    let input_data: Vec<f32> = vec![
        0.091099896,
        -0.01829446,
        -0.3659484,
        0.28410032,
        -0.12125026,
        -0.006616009,
        0.38809127,
        -0.22455512,
    ];
    let weight_data: Vec<f32> = vec![
        -0.26592362,
        0.02789675,
        0.072805166,
        0.05095168,
        0.020417947,
        -0.047518414,
        0.04381553,
        0.0060153534,
        -0.114969574,
        -0.17733477,
        0.30928606,
        0.0056484127,
        0.08960388,
        -0.27270448,
        0.14847396,
        -0.17960812,
        0.01788955,
        0.099938765,
        0.039435137,
        -0.024844,
        -0.12958767,
        0.22043331,
        0.17204843,
        0.22024006,
        0.05936845,
        0.17100939,
        -0.39674523,
        -0.15914507,
        0.14461797,
        -0.20505407,
        0.12749597,
        0.321397,
        0.13995846,
        -0.10619818,
        0.045285575,
        0.045598604,
        -0.0071525453,
        0.109454446,
        -0.15825303,
        -0.2646342,
        0.092085086,
        0.07014948,
        -0.19062495,
        -0.24360456,
        -0.09368397,
        0.07878212,
        0.2973635,
        0.11210034,
    ];
    let bias_data: Vec<f32> = vec![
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
    let mask_index_data: Vec<i32> = vec![];
    let output_data: Vec<f32> = vec![
        0.2810973,
        0.06951855,
        0.0038009658,
        0.29213354,
        0.3692801,
        0.029495837,
        -0.084964074,
        0.28169215,
    ];
    let batch_size = 1;
    let sequence_length = 2;
    let hidden_size = 4;
    let number_of_heads = 2;
    let is_unidirectional = true;
    run_attention_test(&Args {
        input_data: &input_data,
        weights_data: &weight_data,
        bias_data: &bias_data,
        mask_index_data: &mask_index_data,
        output_data: &output_data,
        batch_size,
        sequence_length,
        hidden_size,
        number_of_heads,
        use_float16: false,
        is_unidirectional,
        ..Args::default()
    });
}

// ContribOpAttentionTest.AttentionEmptyPastState
#[test]
fn attention_empty_past_state() {
    let input_data: Vec<f32> = vec![
        0.091099896,
        -0.01829446,
        -0.3659484,
        0.28410032,
        -0.12125026,
        -0.006616009,
        0.38809127,
        -0.22455512,
    ];
    let weight_data: Vec<f32> = vec![
        -0.26592362,
        0.02789675,
        0.072805166,
        0.05095168,
        0.020417947,
        -0.047518414,
        0.04381553,
        0.0060153534,
        -0.114969574,
        -0.17733477,
        0.30928606,
        0.0056484127,
        0.08960388,
        -0.27270448,
        0.14847396,
        -0.17960812,
        0.01788955,
        0.099938765,
        0.039435137,
        -0.024844,
        -0.12958767,
        0.22043331,
        0.17204843,
        0.22024006,
        0.05936845,
        0.17100939,
        -0.39674523,
        -0.15914507,
        0.14461797,
        -0.20505407,
        0.12749597,
        0.321397,
        0.13995846,
        -0.10619818,
        0.045285575,
        0.045598604,
        -0.0071525453,
        0.109454446,
        -0.15825303,
        -0.2646342,
        0.092085086,
        0.07014948,
        -0.19062495,
        -0.24360456,
        -0.09368397,
        0.07878212,
        0.2973635,
        0.11210034,
    ];
    let bias_data: Vec<f32> = vec![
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
    let mask_index_data: Vec<i32> = vec![];
    let output_data: Vec<f32> = vec![
        0.2810973,
        0.06951855,
        0.0038009658,
        0.29213354,
        0.3692801,
        0.029495837,
        -0.084964074,
        0.28169215,
    ];
    let past_data: Vec<f32> = vec![];
    let present_data: Vec<f32> = vec![
        0.05317507,
        0.12795503,
        0.111256346,
        -0.05108812,
        -0.553458,
        -0.30458093,
        -0.36920223,
        0.060108468,
        0.2810973,
        0.06951855,
        0.45718482,
        -0.010400655,
        0.0038009658,
        0.29213354,
        -0.17697516,
        0.2708689,
    ];
    let batch_size = 1;
    let sequence_length = 2;
    let hidden_size = 4;
    let number_of_heads = 2;
    let is_unidirectional = true;
    let use_past_state = true;
    let past_sequence_length = 0;
    run_attention_test(&Args {
        input_data: &input_data,
        weights_data: &weight_data,
        bias_data: &bias_data,
        mask_index_data: &mask_index_data,
        output_data: &output_data,
        batch_size,
        sequence_length,
        hidden_size,
        number_of_heads,
        use_float16: false,
        is_unidirectional,
        use_past_state,
        past_sequence_length,
        past_data: Some(&past_data),
        present_data: Some(&present_data),
        ..Args::default()
    });
}

// ContribOpAttentionTest.AttentionPastStateBatch1
#[test]
fn attention_past_state_batch_1() {
    let input_data: Vec<f32> = vec![-0.019333266, -0.21813886, 0.16212955, -0.015626367];
    let weight_data: Vec<f32> = vec![
        -0.4738484,
        -0.26136586,
        -0.09780374,
        -0.34988934,
        0.22432406,
        -0.042920556,
        0.41869533,
        0.17441125,
        -0.18825532,
        0.18357256,
        -0.58064836,
        -0.022514876,
        0.08742206,
        0.1473427,
        0.23870145,
        0.2884027,
        0.64908344,
        0.16965826,
        -0.06346885,
        0.40739733,
        -0.030709455,
        0.4110258,
        0.078968085,
        0.16783114,
        0.0038893644,
        0.06946629,
        0.3668052,
        -0.072610594,
        -0.14960581,
        0.020944256,
        -0.09378613,
        -0.13367423,
        0.06061395,
        0.22059144,
        -0.0351991,
        -0.18405692,
        0.2214996,
        -0.18843609,
        -0.014074507,
        0.42524403,
        0.24987127,
        -0.3139642,
        0.14036843,
        0.28541926,
        0.09709841,
        0.09935075,
        -0.012154421,
        0.25758165,
    ];
    let bias_data: Vec<f32> = vec![
        0.48033914,
        -0.5254326,
        -0.42926455,
        -0.2059525,
        -0.1277338,
        -0.09542736,
        -0.35286078,
        -0.07646318,
        -0.045903143,
        -0.037528504,
        -0.0137644885,
        -0.18478283,
    ];
    let mask_index_data: Vec<i32> = vec![];
    let output_data: Vec<f32> = vec![0.20141591, 0.43005896, 0.35745093, 0.19957167];
    let past_data: Vec<f32> = vec![
        0.55445826,
        0.10127074,
        0.71770734,
        0.15915526,
        0.13913247,
        0.7744752,
        0.6604407,
        0.27559045,
        0.3573163,
        0.6203353,
        0.24354559,
        0.22859341,
        0.45075402,
        0.8536599,
        0.097346395,
        0.2885973,
        0.2692618,
        0.65922296,
        0.8177433,
        0.4212271,
        0.34352475,
        0.059609573,
        0.46556228,
        0.7226882,
    ];
    let present_data: Vec<f32> = vec![
        0.55445826,
        0.10127074,
        0.71770734,
        0.15915526,
        0.13913247,
        0.7744752,
        -0.30182117,
        -0.12330482,
        0.6604407,
        0.27559045,
        0.3573163,
        0.6203353,
        0.24354559,
        0.22859341,
        -0.36450946,
        -0.19483691,
        0.45075402,
        0.8536599,
        0.097346395,
        0.2885973,
        0.2692618,
        0.65922296,
        -0.027254611,
        -0.096526355,
        0.8177433,
        0.4212271,
        0.34352475,
        0.059609573,
        0.46556228,
        0.7226882,
        -0.025281552,
        -0.25482416,
    ];
    let batch_size = 1;
    let sequence_length = 1;
    let hidden_size = 4;
    let number_of_heads = 2;
    let is_unidirectional = true;
    let use_past_state = true;
    let past_sequence_length = 3;
    run_attention_test(&Args {
        input_data: &input_data,
        weights_data: &weight_data,
        bias_data: &bias_data,
        mask_index_data: &mask_index_data,
        output_data: &output_data,
        batch_size,
        sequence_length,
        hidden_size,
        number_of_heads,
        use_float16: false,
        is_unidirectional,
        use_past_state,
        past_sequence_length,
        past_data: Some(&past_data),
        present_data: Some(&present_data),
        ..Args::default()
    });
}

// ContribOpAttentionTest.AttentionPastStateBatch2
#[test]
fn attention_past_state_batch_2() {
    let input_data: Vec<f32> = vec![
        -0.10902753,
        0.0041178204,
        0.1871525,
        -0.20399982,
        0.027207348,
        -0.25321805,
        0.12869114,
        0.02313681,
    ];
    let weight_data: Vec<f32> = vec![
        -0.4738484,
        -0.26136586,
        -0.09780374,
        -0.34988934,
        0.22432406,
        -0.042920556,
        0.41869533,
        0.17441125,
        -0.18825532,
        0.18357256,
        -0.58064836,
        -0.022514876,
        0.08742206,
        0.1473427,
        0.23870145,
        0.2884027,
        0.64908344,
        0.16965826,
        -0.06346885,
        0.40739733,
        -0.030709455,
        0.4110258,
        0.078968085,
        0.16783114,
        0.0038893644,
        0.06946629,
        0.3668052,
        -0.072610594,
        -0.14960581,
        0.020944256,
        -0.09378613,
        -0.13367423,
        0.06061395,
        0.22059144,
        -0.0351991,
        -0.18405692,
        0.2214996,
        -0.18843609,
        -0.014074507,
        0.42524403,
        0.24987127,
        -0.3139642,
        0.14036843,
        0.28541926,
        0.09709841,
        0.09935075,
        -0.012154421,
        0.25758165,
    ];
    let bias_data: Vec<f32> = vec![
        0.48033914,
        -0.5254326,
        -0.42926455,
        -0.2059525,
        -0.1277338,
        -0.09542736,
        -0.35286078,
        -0.07646318,
        -0.045903143,
        -0.037528504,
        -0.0137644885,
        -0.18478283,
    ];
    let mask_index_data: Vec<i32> = vec![];
    let output_data: Vec<f32> = vec![
        0.14902574,
        0.6227337,
        0.43022552,
        0.12759127,
        0.26993567,
        0.23553593,
        0.4319065,
        0.086044826,
    ];
    let past_data: Vec<f32> = vec![
        0.42028648,
        0.5585595,
        0.044569403,
        0.7652579,
        0.13962431,
        0.40977913,
        0.36911047,
        0.83399564,
        0.3690532,
        0.91414654,
        0.17300875,
        0.7879379,
        0.10279467,
        0.8050126,
        0.08955052,
        0.8537111,
        0.61801594,
        0.9122294,
        0.8862618,
        0.06977647,
        0.10591964,
        0.8483688,
        0.8352019,
        0.009868085,
        0.3113814,
        0.639998,
        0.28603253,
        0.9889983,
        0.04440521,
        0.95105386,
        0.8127893,
        0.63969064,
        0.14494057,
        0.11349615,
        0.87086016,
        0.20983537,
        0.351074,
        0.90144604,
        0.68950737,
        0.18928574,
        0.18029204,
        0.0745174,
        0.70763874,
        0.48440042,
        0.58114725,
        0.1048766,
        0.736941,
        0.17766342,
    ];
    let present_data: Vec<f32> = vec![
        0.42028648,
        0.5585595,
        0.044569403,
        0.7652579,
        0.13962431,
        0.40977913,
        -0.22849128,
        -0.022080801,
        0.36911047,
        0.83399564,
        0.3690532,
        0.91414654,
        0.17300875,
        0.7879379,
        -0.4449589,
        -0.17704415,
        0.10279467,
        0.8050126,
        0.08955052,
        0.8537111,
        0.61801594,
        0.9122294,
        -0.2994619,
        -0.14412443,
        0.8862618,
        0.06977647,
        0.10591964,
        0.8483688,
        0.8352019,
        0.009868085,
        -0.3342195,
        -0.18547727,
        0.3113814,
        0.639998,
        0.28603253,
        0.9889983,
        0.04440521,
        0.95105386,
        -0.033968594,
        -0.03483373,
        0.8127893,
        0.63969064,
        0.14494057,
        0.11349615,
        0.87086016,
        0.20983537,
        0.04575924,
        -0.26863033,
        0.351074,
        0.90144604,
        0.68950737,
        0.18928574,
        0.18029204,
        0.0745174,
        -0.03320186,
        -0.10592631,
        0.70763874,
        0.48440042,
        0.58114725,
        0.1048766,
        0.736941,
        0.17766342,
        -0.05436956,
        -0.24562015,
    ];
    let batch_size = 2;
    let sequence_length = 1;
    let hidden_size = 4;
    let number_of_heads = 2;
    let is_unidirectional = true;
    let use_past_state = true;
    let past_sequence_length = 3;
    run_attention_test(&Args {
        input_data: &input_data,
        weights_data: &weight_data,
        bias_data: &bias_data,
        mask_index_data: &mask_index_data,
        output_data: &output_data,
        batch_size,
        sequence_length,
        hidden_size,
        number_of_heads,
        use_float16: false,
        is_unidirectional,
        use_past_state,
        past_sequence_length,
        past_data: Some(&past_data),
        present_data: Some(&present_data),
        ..Args::default()
    });
}

// ContribOpAttentionTest.AttentionPastStateBatch2WithPadding
#[test]
fn attention_past_state_batch_2_with_padding() {
    let input_data: Vec<f32> = vec![
        -0.10902753,
        0.0041178204,
        0.1871525,
        -0.20399982,
        0.027207348,
        -0.25321805,
        0.12869114,
        0.02313681,
    ];
    let weight_data: Vec<f32> = vec![
        -0.4738484,
        -0.26136586,
        -0.09780374,
        -0.34988934,
        0.22432406,
        -0.042920556,
        0.41869533,
        0.17441125,
        -0.18825532,
        0.18357256,
        -0.58064836,
        -0.022514876,
        0.08742206,
        0.1473427,
        0.23870145,
        0.2884027,
        0.64908344,
        0.16965826,
        -0.06346885,
        0.40739733,
        -0.030709455,
        0.4110258,
        0.078968085,
        0.16783114,
        0.0038893644,
        0.06946629,
        0.3668052,
        -0.072610594,
        -0.14960581,
        0.020944256,
        -0.09378613,
        -0.13367423,
        0.06061395,
        0.22059144,
        -0.0351991,
        -0.18405692,
        0.2214996,
        -0.18843609,
        -0.014074507,
        0.42524403,
        0.24987127,
        -0.3139642,
        0.14036843,
        0.28541926,
        0.09709841,
        0.09935075,
        -0.012154421,
        0.25758165,
    ];
    let bias_data: Vec<f32> = vec![
        0.48033914,
        -0.5254326,
        -0.42926455,
        -0.2059525,
        -0.1277338,
        -0.09542736,
        -0.35286078,
        -0.07646318,
        -0.045903143,
        -0.037528504,
        -0.0137644885,
        -0.18478283,
    ];
    let mask_index_data: Vec<i32> = vec![4, 3, 0, 2];
    let output_data: Vec<f32> = vec![
        0.14902574, 0.6227337, 0.43022552, 0.12759127, 0.18029204, 0.0745174, 0.736941, 0.17766342,
    ];
    let past_data: Vec<f32> = vec![
        0.42028648,
        0.5585595,
        0.044569403,
        0.7652579,
        0.13962431,
        0.40977913,
        0.36911047,
        0.83399564,
        0.3690532,
        0.91414654,
        0.17300875,
        0.7879379,
        0.10279467,
        0.8050126,
        0.08955052,
        0.8537111,
        0.61801594,
        0.9122294,
        0.8862618,
        0.06977647,
        0.10591964,
        0.8483688,
        0.8352019,
        0.009868085,
        0.3113814,
        0.639998,
        0.28603253,
        0.9889983,
        0.04440521,
        0.95105386,
        0.8127893,
        0.63969064,
        0.14494057,
        0.11349615,
        0.87086016,
        0.20983537,
        0.351074,
        0.90144604,
        0.68950737,
        0.18928574,
        0.18029204,
        0.0745174,
        0.70763874,
        0.48440042,
        0.58114725,
        0.1048766,
        0.736941,
        0.17766342,
    ];
    let present_data: Vec<f32> = vec![
        0.42028648,
        0.5585595,
        0.044569403,
        0.7652579,
        0.13962431,
        0.40977913,
        -0.22849128,
        -0.022080801,
        0.36911047,
        0.83399564,
        0.3690532,
        0.91414654,
        0.17300875,
        0.7879379,
        -0.4449589,
        -0.17704415,
        0.10279467,
        0.8050126,
        0.08955052,
        0.8537111,
        0.61801594,
        0.9122294,
        -0.2994619,
        -0.14412443,
        0.8862618,
        0.06977647,
        0.10591964,
        0.8483688,
        0.8352019,
        0.009868085,
        -0.3342195,
        -0.18547727,
        0.3113814,
        0.639998,
        0.28603253,
        0.9889983,
        0.04440521,
        0.95105386,
        -0.033968594,
        -0.03483373,
        0.8127893,
        0.63969064,
        0.14494057,
        0.11349615,
        0.87086016,
        0.20983537,
        0.04575924,
        -0.26863033,
        0.351074,
        0.90144604,
        0.68950737,
        0.18928574,
        0.18029204,
        0.0745174,
        -0.03320186,
        -0.10592631,
        0.70763874,
        0.48440042,
        0.58114725,
        0.1048766,
        0.736941,
        0.17766342,
        -0.05436956,
        -0.24562015,
    ];
    let batch_size = 2;
    let sequence_length = 1;
    let hidden_size = 4;
    let number_of_heads = 2;
    let is_unidirectional = true;
    let use_past_state = true;
    let past_sequence_length = 3;
    run_attention_test(&Args {
        input_data: &input_data,
        weights_data: &weight_data,
        bias_data: &bias_data,
        mask_index_data: &mask_index_data,
        output_data: &output_data,
        batch_size,
        sequence_length,
        hidden_size,
        number_of_heads,
        use_float16: false,
        is_unidirectional,
        use_past_state,
        past_sequence_length,
        past_data: Some(&past_data),
        present_data: Some(&present_data),
        mask_type: MaskType::Mask1dEndStart,
        ..Args::default()
    });
}

// ContribOpAttentionTest.AttentionBatch2MaskIndex2
#[test]
fn attention_batch_2_mask_index_2() {
    let input_data: Vec<f32> =
        vec![0.8, -0.5, 0.0, 1., 0.5, 0.2, 0.3, -0.6, 0.8, -0.5, 0.0, 1., 0.5, 0.2, 0.3, -0.6];
    let weight_data: Vec<f32> = vec![
        0.1, -0.2, 0.3, 1.0, 1.1, 0.3, 0.5, 0.2, 0.3, -0.6, 1.5, 2.0, 0.5, 0.1, 0.4, 1.6, 1.0, 2.0,
        0.4, 0.8, 0.9, 0.1, -1.3, 0.7, 0.3, 0.2, 4.0, 2.2, 1.6, 1.1, 0.7, 0.2, 0.4, 1.0, 1.2, 0.5,
        0.2, 0.1, 0.4, 1.6, 2.4, 3.3, 2.1, 4.2, 8.4, 0.0, 2.1, 3.2,
    ];
    let bias_data: Vec<f32> = vec![-0.5, 0.6, 1.2, 2.1, 0.5, 0.7, 0.2, 1.2, 0.5, 0.4, 0.3, 1.2];
    let mask_index_data: Vec<i32> = vec![2, 2, 0, 0];
    let output_data: Vec<f32> = vec![
        3.1495984,
        0.10843669,
        4.25,
        5.6499996,
        3.969679,
        0.073143676,
        4.2499995,
        5.649999,
        3.1495984,
        0.10843669,
        4.25,
        5.6499996,
        3.969679,
        0.073143676,
        4.2499995,
        5.649999,
    ];
    let batch_size = 2;
    let sequence_length = 2;
    let hidden_size = 4;
    let number_of_heads = 2;
    let use_float16 = false;
    let is_unidirectional = false;
    let use_past_state = false;
    let past_sequence_length = 0;
    run_attention_test(&Args {
        input_data: &input_data,
        weights_data: &weight_data,
        bias_data: &bias_data,
        mask_index_data: &mask_index_data,
        output_data: &output_data,
        batch_size,
        sequence_length,
        hidden_size,
        number_of_heads,
        use_float16,
        is_unidirectional,
        use_past_state,
        past_sequence_length,
        past_data: None,
        present_data: None,
        mask_type: MaskType::Mask1dEndStart,
        ..Args::default()
    });
}

// ContribOpAttentionTest.AttentionRightPaddingMaskIndex2
#[test]
fn attention_right_padding_mask_index_2() {
    let input_data: Vec<f32> = vec![0.8, -0.5, 0.0, 1., 0.5, 0.2, 0.3, -0.6];
    let weight_data: Vec<f32> = vec![
        0.1, -0.2, 0.3, 1.0, 1.1, 0.3, 0.5, 0.2, 0.3, -0.6, 1.5, 2.0, 0.5, 0.1, 0.4, 1.6, 1.0, 2.0,
        0.4, 0.8, 0.9, 0.1, -1.3, 0.7, 0.3, 0.2, 4.0, 2.2, 1.6, 1.1, 0.7, 0.2, 0.4, 1.0, 1.2, 0.5,
        0.2, 0.1, 0.4, 1.6, 2.4, 3.3, 2.1, 4.2, 8.4, 0.0, 2.1, 3.2,
    ];
    let bias_data: Vec<f32> = vec![-0.5, 0.6, 1.2, 2.1, 0.5, 0.7, 0.2, 1.2, 0.5, 0.4, 0.3, 1.2];
    let mask_index_data: Vec<i32> = vec![1, 0];
    let output_data: Vec<f32> =
        vec![8.69, -0.13000003, 4.25, 5.6499996, 8.69, -0.13000003, 4.2499995, 5.649999];
    let batch_size = 1;
    let sequence_length = 2;
    let hidden_size = 4;
    let number_of_heads = 2;
    let use_float16 = false;
    let is_unidirectional = false;
    let use_past_state = false;
    let past_sequence_length = 0;
    run_attention_test(&Args {
        input_data: &input_data,
        weights_data: &weight_data,
        bias_data: &bias_data,
        mask_index_data: &mask_index_data,
        output_data: &output_data,
        batch_size,
        sequence_length,
        hidden_size,
        number_of_heads,
        use_float16,
        is_unidirectional,
        use_past_state,
        past_sequence_length,
        past_data: None,
        present_data: None,
        mask_type: MaskType::Mask1dEndStart,
        ..Args::default()
    });
}

// ContribOpAttentionTest.AttentionLeftPaddingMaskIndex2
#[test]
fn attention_left_padding_mask_index_2() {
    let input_data: Vec<f32> = vec![0.5, 0.2, 0.3, -0.6, 0.8, -0.5, 0.0, 1.];
    let weight_data: Vec<f32> = vec![
        0.1, -0.2, 0.3, 1.0, 1.1, 0.3, 0.5, 0.2, 0.3, -0.6, 1.5, 2.0, 0.5, 0.1, 0.4, 1.6, 1.0, 2.0,
        0.4, 0.8, 0.9, 0.1, -1.3, 0.7, 0.3, 0.2, 4.0, 2.2, 1.6, 1.1, 0.7, 0.2, 0.4, 1.0, 1.2, 0.5,
        0.2, 0.1, 0.4, 1.6, 2.4, 3.3, 2.1, 4.2, 8.4, 0.0, 2.1, 3.2,
    ];
    let bias_data: Vec<f32> = vec![-0.5, 0.6, 1.2, 2.1, 0.5, 0.7, 0.2, 1.2, 0.5, 0.4, 0.3, 1.2];
    let mask_index_data: Vec<i32> = vec![2, 1];
    let output_data: Vec<f32> = vec![8.69, -0.13, 4.25, 5.65, 8.69, -0.13, 4.25, 5.65];
    let batch_size = 1;
    let sequence_length = 2;
    let hidden_size = 4;
    let number_of_heads = 2;
    let use_float16 = false;
    let is_unidirectional = false;
    let use_past_state = false;
    let past_sequence_length = 0;
    run_attention_test(&Args {
        input_data: &input_data,
        weights_data: &weight_data,
        bias_data: &bias_data,
        mask_index_data: &mask_index_data,
        output_data: &output_data,
        batch_size,
        sequence_length,
        hidden_size,
        number_of_heads,
        use_float16,
        is_unidirectional,
        use_past_state,
        past_sequence_length,
        past_data: None,
        present_data: None,
        mask_type: MaskType::Mask1dEndStart,
        ..Args::default()
    });
}

// ContribOpAttentionTest.AttentionBatch2LeftPaddingMaskIndex2
#[test]
fn attention_batch_2_left_padding_mask_index_2() {
    let input_data: Vec<f32> =
        vec![0.5, 0.2, 0.3, -0.6, 0.8, -0.5, 0.0, 1., 0.8, -0.5, 0.0, 1., 0.5, 0.2, 0.3, -0.6];
    let weight_data: Vec<f32> = vec![
        0.1, -0.2, 0.3, 1.0, 1.1, 0.3, 0.5, 0.2, 0.3, -0.6, 1.5, 2.0, 0.5, 0.1, 0.4, 1.6, 1.0, 2.0,
        0.4, 0.8, 0.9, 0.1, -1.3, 0.7, 0.3, 0.2, 4.0, 2.2, 1.6, 1.1, 0.7, 0.2, 0.4, 1.0, 1.2, 0.5,
        0.2, 0.1, 0.4, 1.6, 2.4, 3.3, 2.1, 4.2, 8.4, 0.0, 2.1, 3.2,
    ];
    let bias_data: Vec<f32> = vec![-0.5, 0.6, 1.2, 2.1, 0.5, 0.7, 0.2, 1.2, 0.5, 0.4, 0.3, 1.2];
    let mask_index_data: Vec<i32> = vec![2, 2, 1, 0];
    let output_data: Vec<f32> = vec![
        8.69,
        -0.13,
        4.25,
        5.65,
        8.69,
        -0.13,
        4.25,
        5.65,
        3.1495972,
        0.108436726,
        4.25,
        5.65,
        3.969679,
        0.073143676,
        4.25,
        5.65,
    ];
    let batch_size = 2;
    let sequence_length = 2;
    let hidden_size = 4;
    let number_of_heads = 2;
    let use_float16 = false;
    let is_unidirectional = false;
    let use_past_state = false;
    let past_sequence_length = 0;
    run_attention_test(&Args {
        input_data: &input_data,
        weights_data: &weight_data,
        bias_data: &bias_data,
        mask_index_data: &mask_index_data,
        output_data: &output_data,
        batch_size,
        sequence_length,
        hidden_size,
        number_of_heads,
        use_float16,
        is_unidirectional,
        use_past_state,
        past_sequence_length,
        past_data: None,
        present_data: None,
        mask_type: MaskType::Mask1dEndStart,
        ..Args::default()
    });
}

// ContribOpAttentionTest.AttentionMaskIndex1DClampOOB
#[test]
fn attention_mask_index_1d_clamp_oob() {
    let input_data: Vec<f32> = vec![0.8, -0.5, 0.0, 1., 0.5, 0.2, 0.3, -0.6];
    let weight_data: Vec<f32> = vec![
        0.1, -0.2, 0.3, 1.0, 1.1, 0.3, 0.5, 0.2, 0.3, -0.6, 1.5, 2.0, 0.5, 0.1, 0.4, 1.6, 1.0, 2.0,
        0.4, 0.8, 0.9, 0.1, -1.3, 0.7, 0.3, 0.2, 4.0, 2.2, 1.6, 1.1, 0.7, 0.2, 0.4, 1.0, 1.2, 0.5,
        0.2, 0.1, 0.4, 1.6, 2.4, 3.3, 2.1, 4.2, 8.4, 0.0, 2.1, 3.2,
    ];
    let bias_data: Vec<f32> = vec![-0.5, 0.6, 1.2, 2.1, 0.5, 0.7, 0.2, 1.2, 0.5, 0.4, 0.3, 1.2];
    let mask_index_data_end_oob: Vec<i32> = vec![999];
    let output_data: Vec<f32> =
        vec![3.1495984, 0.10843669, 4.25, 5.6499996, 3.969679, 0.073143676, 4.2499995, 5.649999];
    let batch_size = 1;
    let sequence_length = 2;
    let hidden_size = 4;
    let number_of_heads = 2;
    run_attention_test(&Args {
        input_data: &input_data,
        weights_data: &weight_data,
        bias_data: &bias_data,
        mask_index_data: &mask_index_data_end_oob,
        output_data: &output_data,
        batch_size,
        sequence_length,
        hidden_size,
        number_of_heads,
        ..Args::default()
    });
    let mask_index_data_start_neg: Vec<i32> = vec![2, -5];
    run_attention_test(&Args {
        input_data: &input_data,
        weights_data: &weight_data,
        bias_data: &bias_data,
        mask_index_data: &mask_index_data_start_neg,
        output_data: &output_data,
        batch_size,
        sequence_length,
        hidden_size,
        number_of_heads,
        mask_type: MaskType::Mask1dEndStart,
        ..Args::default()
    });
}

// ContribOpAttentionTest.Attention3DMask
#[test]
fn attention_3d_mask() {
    let input_data: Vec<f32> =
        vec![0.5, 0.2, 0.3, -0.6, 0.8, -0.5, 0.0, 1., 0.8, -0.5, 0.0, 1., 0.5, 0.2, 0.3, -0.6];
    let weight_data: Vec<f32> = vec![
        0.1, -0.2, 0.3, 1.0, 1.1, 0.3, 0.5, 0.2, 0.3, -0.6, 1.5, 2.0, 0.5, 0.1, 0.4, 1.6, 1.0, 2.0,
        0.4, 0.8, 0.9, 0.1, -1.3, 0.7, 0.3, 0.2, 4.0, 2.2, 1.6, 1.1, 0.7, 0.2, 0.4, 1.0, 1.2, 0.5,
        0.2, 0.1, 0.4, 1.6, 2.4, 3.3, 2.1, 4.2, 8.4, 0.0, 2.1, 3.2,
    ];
    let bias_data: Vec<f32> = vec![-0.5, 0.6, 1.2, 2.1, 0.5, 0.7, 0.2, 1.2, 0.5, 0.4, 0.3, 1.2];
    let mask_index_data: Vec<i32> = vec![0, 1, 0, 1, 1, 1, 1, 1];
    let output_data: Vec<f32> = vec![
        8.69,
        -0.13,
        4.25,
        5.65,
        8.69,
        -0.13,
        4.25,
        5.65,
        3.1495972,
        0.108436726,
        4.25,
        5.65,
        3.969679,
        0.073143676,
        4.25,
        5.65,
    ];
    let batch_size = 2;
    let sequence_length = 2;
    let hidden_size = 4;
    let number_of_heads = 2;
    let use_float16 = false;
    let is_unidirectional = false;
    let use_past_state = false;
    let past_sequence_length = 0;
    run_attention_test(&Args {
        input_data: &input_data,
        weights_data: &weight_data,
        bias_data: &bias_data,
        mask_index_data: &mask_index_data,
        output_data: &output_data,
        batch_size,
        sequence_length,
        hidden_size,
        number_of_heads,
        use_float16,
        is_unidirectional,
        use_past_state,
        past_sequence_length,
        past_data: None,
        present_data: None,
        mask_type: MaskType::Mask3dAttention,
        ..Args::default()
    });
}

// ContribOpAttentionTest.AttentionBatch2AttentionMask
#[test]
fn attention_batch_2_attention_mask() {
    let input_data: Vec<f32> =
        vec![0.5, 0.2, 0.3, -0.6, 0.8, -0.5, 0.0, 1., 0.8, -0.5, 0.0, 1., 0.5, 0.2, 0.3, -0.6];
    let weight_data: Vec<f32> = vec![
        0.1, -0.2, 0.3, 1.0, 1.1, 0.3, 0.5, 0.2, 0.3, -0.6, 1.5, 2.0, 0.5, 0.1, 0.4, 1.6, 1.0, 2.0,
        0.4, 0.8, 0.9, 0.1, -1.3, 0.7, 0.3, 0.2, 4.0, 2.2, 1.6, 1.1, 0.7, 0.2, 0.4, 1.0, 1.2, 0.5,
        0.2, 0.1, 0.4, 1.6, 2.4, 3.3, 2.1, 4.2, 8.4, 0.0, 2.1, 3.2,
    ];
    let bias_data: Vec<f32> = vec![-0.5, 0.6, 1.2, 2.1, 0.5, 0.7, 0.2, 1.2, 0.5, 0.4, 0.3, 1.2];
    let mask_index_data: Vec<i32> = vec![0, 1, 1, 1];
    let output_data: Vec<f32> = vec![
        8.69,
        -0.13,
        4.25,
        5.65,
        8.69,
        -0.13,
        4.25,
        5.65,
        3.1495972,
        0.108436726,
        4.25,
        5.65,
        3.969679,
        0.073143676,
        4.25,
        5.65,
    ];
    let batch_size = 2;
    let sequence_length = 2;
    let hidden_size = 4;
    let number_of_heads = 2;
    let use_float16 = false;
    let is_unidirectional = false;
    let use_past_state = false;
    let past_sequence_length = 0;
    run_attention_test(&Args {
        input_data: &input_data,
        weights_data: &weight_data,
        bias_data: &bias_data,
        mask_index_data: &mask_index_data,
        output_data: &output_data,
        batch_size,
        sequence_length,
        hidden_size,
        number_of_heads,
        use_float16,
        is_unidirectional,
        use_past_state,
        past_sequence_length,
        past_data: None,
        present_data: None,
        mask_type: MaskType::Mask2dKeyPadding,
        ..Args::default()
    });
}

// ContribOpAttentionTest.AttentionUnidirectional3DMask
#[test]
fn attention_unidirectional_3d_mask() {
    let input_data: Vec<f32> =
        vec![0.5, 0.2, 0.3, -0.6, 0.8, -0.5, 0.0, 1., 0.8, -0.5, 0.0, 1., 0.5, 0.2, 0.3, -0.6];
    let weight_data: Vec<f32> = vec![
        0.1, -0.2, 0.3, 1.0, 1.1, 0.3, 0.5, 0.2, 0.3, -0.6, 1.5, 2.0, 0.5, 0.1, 0.4, 1.6, 1.0, 2.0,
        0.4, 0.8, 0.9, 0.1, -1.3, 0.7, 0.3, 0.2, 4.0, 2.2, 1.6, 1.1, 0.7, 0.2, 0.4, 1.0, 1.2, 0.5,
        0.2, 0.1, 0.4, 1.6, 2.4, 3.3, 2.1, 4.2, 8.4, 0.0, 2.1, 3.2,
    ];
    let bias_data: Vec<f32> = vec![-0.5, 0.6, 1.2, 2.1, 0.5, 0.7, 0.2, 1.2, 0.5, 0.4, 0.3, 1.2];
    let mask_index_data: Vec<i32> = vec![0, 1, 0, 1, 1, 1, 1, 1];
    let output_data: Vec<f32> = vec![
        -4.09, 0.42, -0.11, 0.57, 8.69, -0.13, 4.25, 5.65, 8.69, -0.13, 4.25, 5.65, 3.969679,
        0.07314367, 4.25, 5.65,
    ];
    let batch_size = 2;
    let sequence_length = 2;
    let hidden_size = 4;
    let number_of_heads = 2;
    let use_float16 = false;
    let is_unidirectional = true;
    let use_past_state = false;
    let past_sequence_length = 0;
    run_attention_test(&Args {
        input_data: &input_data,
        weights_data: &weight_data,
        bias_data: &bias_data,
        mask_index_data: &mask_index_data,
        output_data: &output_data,
        batch_size,
        sequence_length,
        hidden_size,
        number_of_heads,
        use_float16,
        is_unidirectional,
        use_past_state,
        past_sequence_length,
        past_data: None,
        present_data: None,
        mask_type: MaskType::Mask3dAttention,
        ..Args::default()
    });
}

// ContribOpAttentionTest.AttentionUnidirectionalAttentionMask
#[test]
fn attention_unidirectional_attention_mask() {
    let input_data: Vec<f32> =
        vec![0.5, 0.2, 0.3, -0.6, 0.8, -0.5, 0.0, 1., 0.8, -0.5, 0.0, 1., 0.5, 0.2, 0.3, -0.6];
    let weight_data: Vec<f32> = vec![
        0.1, -0.2, 0.3, 1.0, 1.1, 0.3, 0.5, 0.2, 0.3, -0.6, 1.5, 2.0, 0.5, 0.1, 0.4, 1.6, 1.0, 2.0,
        0.4, 0.8, 0.9, 0.1, -1.3, 0.7, 0.3, 0.2, 4.0, 2.2, 1.6, 1.1, 0.7, 0.2, 0.4, 1.0, 1.2, 0.5,
        0.2, 0.1, 0.4, 1.6, 2.4, 3.3, 2.1, 4.2, 8.4, 0.0, 2.1, 3.2,
    ];
    let bias_data: Vec<f32> = vec![-0.5, 0.6, 1.2, 2.1, 0.5, 0.7, 0.2, 1.2, 0.5, 0.4, 0.3, 1.2];
    let mask_index_data: Vec<i32> = vec![0, 1, 1, 1];
    let output_data: Vec<f32> = vec![
        -4.09, 0.42, -0.11, 0.57, 8.69, -0.13, 4.25, 5.65, 8.69, -0.13, 4.25, 5.65, 3.969679,
        0.07314367, 4.25, 5.65,
    ];
    let batch_size = 2;
    let sequence_length = 2;
    let hidden_size = 4;
    let number_of_heads = 2;
    let use_float16 = false;
    let is_unidirectional = true;
    let use_past_state = false;
    let past_sequence_length = 0;
    run_attention_test(&Args {
        input_data: &input_data,
        weights_data: &weight_data,
        bias_data: &bias_data,
        mask_index_data: &mask_index_data,
        output_data: &output_data,
        batch_size,
        sequence_length,
        hidden_size,
        number_of_heads,
        use_float16,
        is_unidirectional,
        use_past_state,
        past_sequence_length,
        past_data: None,
        present_data: None,
        mask_type: MaskType::Mask2dKeyPadding,
        ..Args::default()
    });
}

// ContribOpAttentionTest.AttentionWithNormFactor
#[test]
fn attention_with_norm_factor() {
    let input_data: Vec<f32> =
        vec![0.5, 0.2, 0.3, -0.6, 0.8, -0.5, 0.0, 1., 0.8, -0.5, 0.0, 1., 0.5, 0.2, 0.3, -0.6];
    let weight_data: Vec<f32> = vec![
        0.1, -0.2, 0.3, 1.0, 1.1, 0.3, 0.5, 0.2, 0.3, -0.6, 1.5, 2.0, 0.5, 0.1, 0.4, 1.6, 1.0, 2.0,
        0.4, 0.8, 0.9, 0.1, -1.3, 0.7, 0.3, 0.2, 4.0, 2.2, 1.6, 1.1, 0.7, 0.2, 0.4, 1.0, 1.2, 0.5,
        0.2, 0.1, 0.4, 1.6, 2.4, 3.3, 2.1, 4.2, 8.4, 0.0, 2.1, 3.2,
    ];
    let bias_data: Vec<f32> = vec![-0.5, 0.6, 1.2, 2.1, 0.5, 0.7, 0.2, 1.2, 0.5, 0.4, 0.3, 1.2];
    let mask_index_data: Vec<i32> = vec![0, 1, 1, 1];
    let output_data: Vec<f32> = vec![
        -4.09, 0.42, -0.11, 0.57, 8.69, -0.13, 4.25, 5.65, 8.69, -0.13, 4.25, 5.65, 3.969679,
        0.07314367, 4.25, 5.65,
    ];
    let batch_size = 2;
    let sequence_length = 2;
    let hidden_size = 4;
    let number_of_heads = 2;
    let use_float16 = false;
    let is_unidirectional = true;
    let use_past_state = false;
    let past_sequence_length = 0;
    run_attention_test(&Args {
        input_data: &input_data,
        weights_data: &weight_data,
        bias_data: &bias_data,
        mask_index_data: &mask_index_data,
        output_data: &output_data,
        batch_size,
        sequence_length,
        hidden_size,
        number_of_heads,
        use_float16,
        is_unidirectional,
        use_past_state,
        past_sequence_length,
        past_data: None,
        present_data: None,
        mask_type: MaskType::Mask2dKeyPadding,
        input_hidden_size: 0,
        max_sequence_length: 0,
        disable_cpu: false,
        disable_cuda: false,
        disable_dml: false,
        disable_webgpu: false,
        qkv_sizes: &[],
        attention_bias_data: &[],
        kv_sequence_length: 0,
        past_present_share_buffer: false,
        use_scale: true,
        ..Args::default()
    });
}

// ContribOpAttentionTest.AttentionMask1DEndNoWord
#[test]
fn attention_mask_1d_end_no_word() {
    let input_data: Vec<f32> =
        vec![0.5, 0.2, 0.3, -0.6, 0.8, -0.5, 0.0, 1., 0.8, -0.5, 0.0, 1., 0.5, 0.2, 0.3, -0.6];
    let weight_data: Vec<f32> = vec![
        0.1, -0.2, 0.3, 1.0, 1.1, 0.3, 0.5, 0.2, 0.3, -0.6, 1.5, 2.0, 0.5, 0.1, 0.4, 1.6, 1.0, 2.0,
        0.4, 0.8, 0.9, 0.1, -1.3, 0.7, 0.3, 0.2, 4.0, 2.2, 1.6, 1.1, 0.7, 0.2, 0.4, 1.0, 1.2, 0.5,
        0.2, 0.1, 0.4, 1.6, 2.4, 3.3, 2.1, 4.2, 8.4, 0.0, 2.1, 3.2,
    ];
    let bias_data: Vec<f32> = vec![-0.5, 0.6, 1.2, 2.1, 0.5, 0.7, 0.2, 1.2, 0.5, 0.4, 0.3, 1.2];
    let mask_index_data: Vec<i32> = vec![0, 0];
    let output_data: Vec<f32> = vec![
        3.9672453, 0.07324841, 4.25, 5.65, 3.149847, 0.10842596, 4.25, 5.65, 3.149847, 0.10842596,
        4.25, 5.65, 3.9672453, 0.07324841, 4.25, 5.65,
    ];
    let batch_size = 2;
    let sequence_length = 2;
    let hidden_size = 4;
    let number_of_heads = 2;
    let use_float16 = false;
    let is_unidirectional = false;
    let use_past_state = false;
    let past_sequence_length = 0;
    run_attention_test(&Args {
        input_data: &input_data,
        weights_data: &weight_data,
        bias_data: &bias_data,
        mask_index_data: &mask_index_data,
        output_data: &output_data,
        batch_size,
        sequence_length,
        hidden_size,
        number_of_heads,
        use_float16,
        is_unidirectional,
        use_past_state,
        past_sequence_length,
        past_data: None,
        present_data: None,
        mask_type: MaskType::Mask1dKeySeqLen,
        ..Args::default()
    });
}

// ContribOpAttentionTest.AttentionMask1DNoWord
#[test]
fn attention_mask_1d_no_word() {
    let input_data: Vec<f32> =
        vec![0.5, 0.2, 0.3, -0.6, 0.8, -0.5, 0.0, 1., 0.8, -0.5, 0.0, 1., 0.5, 0.2, 0.3, -0.6];
    let weight_data: Vec<f32> = vec![
        0.1, -0.2, 0.3, 1.0, 1.1, 0.3, 0.5, 0.2, 0.3, -0.6, 1.5, 2.0, 0.5, 0.1, 0.4, 1.6, 1.0, 2.0,
        0.4, 0.8, 0.9, 0.1, -1.3, 0.7, 0.3, 0.2, 4.0, 2.2, 1.6, 1.1, 0.7, 0.2, 0.4, 1.0, 1.2, 0.5,
        0.2, 0.1, 0.4, 1.6, 2.4, 3.3, 2.1, 4.2, 8.4, 0.0, 2.1, 3.2,
    ];
    let bias_data: Vec<f32> = vec![-0.5, 0.6, 1.2, 2.1, 0.5, 0.7, 0.2, 1.2, 0.5, 0.4, 0.3, 1.2];
    let mask_index_data: Vec<i32> = vec![0, 0, 2, 2];
    let output_data: Vec<f32> = vec![
        3.9672453, 0.07324841, 4.25, 5.65, 3.149847, 0.10842596, 4.25, 5.65, 3.149847, 0.10842596,
        4.25, 5.65, 3.9672453, 0.07324841, 4.25, 5.65,
    ];
    let batch_size = 2;
    let sequence_length = 2;
    let hidden_size = 4;
    let number_of_heads = 2;
    let use_float16 = false;
    let is_unidirectional = false;
    let use_past_state = false;
    let past_sequence_length = 0;
    run_attention_test(&Args {
        input_data: &input_data,
        weights_data: &weight_data,
        bias_data: &bias_data,
        mask_index_data: &mask_index_data,
        output_data: &output_data,
        batch_size,
        sequence_length,
        hidden_size,
        number_of_heads,
        use_float16,
        is_unidirectional,
        use_past_state,
        past_sequence_length,
        past_data: None,
        present_data: None,
        mask_type: MaskType::Mask1dEndStart,
        ..Args::default()
    });
}

// ContribOpAttentionTest.AttentionMask2DNoWord
#[test]
fn attention_mask_2d_no_word() {
    let input_data: Vec<f32> =
        vec![0.5, 0.2, 0.3, -0.6, 0.8, -0.5, 0.0, 1., 0.8, -0.5, 0.0, 1., 0.5, 0.2, 0.3, -0.6];
    let weight_data: Vec<f32> = vec![
        0.1, -0.2, 0.3, 1.0, 1.1, 0.3, 0.5, 0.2, 0.3, -0.6, 1.5, 2.0, 0.5, 0.1, 0.4, 1.6, 1.0, 2.0,
        0.4, 0.8, 0.9, 0.1, -1.3, 0.7, 0.3, 0.2, 4.0, 2.2, 1.6, 1.1, 0.7, 0.2, 0.4, 1.0, 1.2, 0.5,
        0.2, 0.1, 0.4, 1.6, 2.4, 3.3, 2.1, 4.2, 8.4, 0.0, 2.1, 3.2,
    ];
    let bias_data: Vec<f32> = vec![-0.5, 0.6, 1.2, 2.1, 0.5, 0.7, 0.2, 1.2, 0.5, 0.4, 0.3, 1.2];
    let mask_index_data: Vec<i32> = vec![0, 0, 0, 0];
    let output_data: Vec<f32> = vec![
        3.9672453, 0.07324841, 4.25, 5.65, 3.149847, 0.10842596, 4.25, 5.65, 3.149847, 0.10842596,
        4.25, 5.65, 3.9672453, 0.07324841, 4.25, 5.65,
    ];
    let batch_size = 2;
    let sequence_length = 2;
    let hidden_size = 4;
    let number_of_heads = 2;
    let use_float16 = false;
    let is_unidirectional = false;
    let use_past_state = false;
    let past_sequence_length = 0;
    run_attention_test(&Args {
        input_data: &input_data,
        weights_data: &weight_data,
        bias_data: &bias_data,
        mask_index_data: &mask_index_data,
        output_data: &output_data,
        batch_size,
        sequence_length,
        hidden_size,
        number_of_heads,
        use_float16,
        is_unidirectional,
        use_past_state,
        past_sequence_length,
        past_data: None,
        present_data: None,
        mask_type: MaskType::Mask2dKeyPadding,
        ..Args::default()
    });
}

// ContribOpAttentionTest.AttentionMask3DNoWord
#[test]
fn attention_mask_3d_no_word() {
    let input_data: Vec<f32> =
        vec![0.5, 0.2, 0.3, -0.6, 0.8, -0.5, 0.0, 1., 0.8, -0.5, 0.0, 1., 0.5, 0.2, 0.3, -0.6];
    let weight_data: Vec<f32> = vec![
        0.1, -0.2, 0.3, 1.0, 1.1, 0.3, 0.5, 0.2, 0.3, -0.6, 1.5, 2.0, 0.5, 0.1, 0.4, 1.6, 1.0, 2.0,
        0.4, 0.8, 0.9, 0.1, -1.3, 0.7, 0.3, 0.2, 4.0, 2.2, 1.6, 1.1, 0.7, 0.2, 0.4, 1.0, 1.2, 0.5,
        0.2, 0.1, 0.4, 1.6, 2.4, 3.3, 2.1, 4.2, 8.4, 0.0, 2.1, 3.2,
    ];
    let bias_data: Vec<f32> = vec![-0.5, 0.6, 1.2, 2.1, 0.5, 0.7, 0.2, 1.2, 0.5, 0.4, 0.3, 1.2];
    let mask_index_data: Vec<i32> = vec![0, 0, 0, 0, 0, 0, 0, 0];
    let output_data: Vec<f32> = vec![
        3.9672453, 0.07324841, 4.25, 5.65, 3.149847, 0.10842596, 4.25, 5.65, 3.149847, 0.10842596,
        4.25, 5.65, 3.9672453, 0.07324841, 4.25, 5.65,
    ];
    let batch_size = 2;
    let sequence_length = 2;
    let hidden_size = 4;
    let number_of_heads = 2;
    let use_float16 = false;
    let is_unidirectional = false;
    let use_past_state = false;
    let past_sequence_length = 0;
    run_attention_test(&Args {
        input_data: &input_data,
        weights_data: &weight_data,
        bias_data: &bias_data,
        mask_index_data: &mask_index_data,
        output_data: &output_data,
        batch_size,
        sequence_length,
        hidden_size,
        number_of_heads,
        use_float16,
        is_unidirectional,
        use_past_state,
        past_sequence_length,
        past_data: None,
        present_data: None,
        mask_type: MaskType::Mask3dAttention,
        ..Args::default()
    });
}

// ContribOpAttentionTest.AttentionDummyMask2D
#[test]
fn attention_dummy_mask_2d() {
    let input_data: Vec<f32> =
        vec![0.5, 0.2, 0.3, -0.6, 0.8, -0.5, 0.0, 1., 0.8, -0.5, 0.0, 1., 0.5, 0.2, 0.3, -0.6];
    let weight_data: Vec<f32> = vec![
        0.1, -0.2, 0.3, 1.0, 1.1, 0.3, 0.5, 0.2, 0.3, -0.6, 1.5, 2.0, 0.5, 0.1, 0.4, 1.6, 1.0, 2.0,
        0.4, 0.8, 0.9, 0.1, -1.3, 0.7, 0.3, 0.2, 4.0, 2.2, 1.6, 1.1, 0.7, 0.2, 0.4, 1.0, 1.2, 0.5,
        0.2, 0.1, 0.4, 1.6, 2.4, 3.3, 2.1, 4.2, 8.4, 0.0, 2.1, 3.2,
    ];
    let bias_data: Vec<f32> = vec![-0.5, 0.6, 1.2, 2.1, 0.5, 0.7, 0.2, 1.2, 0.5, 0.4, 0.3, 1.2];
    let mask_index_data: Vec<i32> = vec![1, 1];
    let output_data: Vec<f32> = vec![
        3.969679,
        0.073143676,
        4.25,
        5.65,
        3.1495984,
        0.10843669,
        4.25,
        5.65,
        3.1495984,
        0.10843669,
        4.25,
        5.65,
        3.969679,
        0.073143676,
        4.25,
        5.65,
    ];
    let batch_size = 2;
    let sequence_length = 2;
    let hidden_size = 4;
    let number_of_heads = 2;
    let use_float16 = false;
    let is_unidirectional = false;
    let use_past_state = false;
    let past_sequence_length = 0;
    run_attention_test(&Args {
        input_data: &input_data,
        weights_data: &weight_data,
        bias_data: &bias_data,
        mask_index_data: &mask_index_data,
        output_data: &output_data,
        batch_size,
        sequence_length,
        hidden_size,
        number_of_heads,
        use_float16,
        is_unidirectional,
        use_past_state,
        past_sequence_length,
        past_data: None,
        present_data: None,
        mask_type: MaskType::Mask2dDummy,
        ..Args::default()
    });
}

// ContribOpAttentionTest.AttentionMaskIndexOutOfRange
#[test]
fn attention_mask_index_out_of_range() {
    let input_data: Vec<f32> =
        vec![0.8, -0.5, 0.0, 1., 0.5, 0.2, 0.3, -0.6, 0.8, -0.5, 0.0, 1., 0.5, 0.2, 0.3, -0.6];
    let weight_data: Vec<f32> = vec![
        0.1, -0.2, 0.3, 1.0, 1.1, 0.3, 0.5, 0.2, 0.3, -0.6, 1.5, 2.0, 0.5, 0.1, 0.4, 1.6, 1.0, 2.0,
        0.4, 0.8, 0.9, 0.1, -1.3, 0.7, 0.3, 0.2, 4.0, 2.2, 1.6, 1.1, 0.7, 0.2, 0.4, 1.0, 1.2, 0.5,
        0.2, 0.1, 0.4, 1.6, 2.4, 3.3, 2.1, 4.2, 8.4, 0.0, 2.1, 3.2,
    ];
    let bias_data: Vec<f32> = vec![-0.5, 0.6, 1.2, 2.1, 0.5, 0.7, 0.2, 1.2, 0.5, 0.4, 0.3, 1.2];
    let mask_index_data: Vec<i32> = vec![3, 2, 0, -1];
    let output_data: Vec<f32> = vec![
        3.1495984,
        0.10843669,
        4.25,
        5.6499996,
        3.969679,
        0.073143676,
        4.2499995,
        5.649999,
        3.1495984,
        0.10843669,
        4.25,
        5.6499996,
        3.969679,
        0.073143676,
        4.2499995,
        5.649999,
    ];
    let batch_size = 2;
    let sequence_length = 2;
    let hidden_size = 4;
    let number_of_heads = 2;
    let use_float16 = false;
    let is_unidirectional = false;
    let use_past_state = false;
    let past_sequence_length = 0;
    run_attention_test(&Args {
        input_data: &input_data,
        weights_data: &weight_data,
        bias_data: &bias_data,
        mask_index_data: &mask_index_data,
        output_data: &output_data,
        batch_size,
        sequence_length,
        hidden_size,
        number_of_heads,
        use_float16,
        is_unidirectional,
        use_past_state,
        past_sequence_length,
        past_data: None,
        present_data: None,
        mask_type: MaskType::Mask1dEndStart,
        ..Args::default()
    });
}

// ContribOpAttentionTest.AttentionPrunedModel
#[test]
fn attention_pruned_model() {
    let input_data: Vec<f32> = vec![
        0.5, 0.2, 0.3, -0.6, 0.0, 1.0, 0.8, -0.5, 0.0, 1., 2.0, 3.0, 0.8, -0.5, 0.0, 1., 4.0, 5.0,
        0.5, 0.2, 0.3, -0.6, 6.0, 7.0,
    ];
    let weight_data: Vec<f32> = vec![
        0.1, -0.2, 0.3, 1.0, 1.1, 0.3, 0.5, 0.2, 0.3, -0.6, 1.5, 2.0, 0.5, 0.1, 0.4, 1.6, 1.0, 2.0,
        0.4, 0.8, 0.9, 0.1, -1.3, 0.7, 0.3, 0.2, 4.0, 2.2, 1.6, 1.1, 0.7, 0.2, 0.4, 1.0, 1.2, 0.5,
        0.2, 0.1, 0.4, 1.6, 2.4, 3.3, 2.1, 4.2, 8.4, 0.0, 2.1, 3.2, 0.1, 0.2, 0.3, 0.4, 0.5, 0.6,
        0.7, 0.8, 0.9, 1.0, 1.1, 1.2, 1.2, 1.1, 1.0, 0.9, 0.8, 0.7, 0.6, 0.5, 0.4, 0.3, 0.2, 0.1,
    ];
    let bias_data: Vec<f32> = vec![-0.5, 0.6, 1.2, 2.1, 0.5, 0.7, 0.2, 1.2, 0.5, 0.4, 0.3, 1.2];
    let mask_data: Vec<i32> = vec![1, 1, 1, 1];
    let output_data: Vec<f32> = vec![
        11.689527, 2.769937, 7.05, 8.35, 11.69, 2.77, 7.05, 8.35, 14.276558, 5.374159, 9.650001,
        10.95, 14.289073, 5.370287, 9.650001, 10.95,
    ];
    let batch_size = 2;
    let sequence_length = 2;
    let input_hidden_size = 6;
    let hidden_size = 4;
    let number_of_heads = 2;
    let use_float16 = false;
    let is_unidirectional = false;
    let use_past_state = false;
    let past_sequence_length = 0;
    run_attention_test(&Args {
        input_data: &input_data,
        weights_data: &weight_data,
        bias_data: &bias_data,
        mask_index_data: &mask_data,
        output_data: &output_data,
        batch_size,
        sequence_length,
        hidden_size,
        number_of_heads,
        use_float16,
        is_unidirectional,
        use_past_state,
        past_sequence_length,
        past_data: None,
        present_data: None,
        mask_type: MaskType::Mask2dKeyPadding,
        input_hidden_size,
        ..Args::default()
    });
}
