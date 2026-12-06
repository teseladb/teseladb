// Origin: f5dbf733be010e8afad674f357af777e4108cd6a2e7d022d0d67de1ff545655b
//! The tests of LinearAttention of the original's own domain (026 T261), translated from the original's
//! `test/contrib_ops/linear_attention_op_test.cc`: those that run on its CPU provider. Each compares the kernel with
//! the original's reference recurrence (`LinearAttentionReference`, `LinearAttentionGQAReference`), computed here on
//! the same inputs, with the original's tolerances. The tests of its CUDA provider stay out (the rejected shapes of
//! `CudaRejects*`, `StateWindowRejectsEmptySequence` and the tests of `state_window`, which only its CUDA kernel takes).
//! The tests of `linear_attention_gates_op_test.cc` are of LinearAttentionGate and GatedRMSNorm, which the original's
//! CPU provider does not register.

use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::tests::support::OpTester;

const LINEAR_ATTENTION: &str = "LinearAttention";
const CONTRIB_VERSION: i64 = 1;
const LINEAR: &str = "linear";
const GATED: &str = "gated";
const DELTA: &str = "delta";
const GATED_DELTA: &str = "gated_delta";
/// The absolute and relative tolerance of the outputs.
const TOLERANCE: f64 = 0.005;

fn has_decay(rule: &str) -> bool {
    rule == GATED || rule == GATED_DELTA
}

fn has_beta(rule: &str) -> bool {
    rule == DELTA || rule == GATED_DELTA
}

/// The heads of a test: of the query, of the values (and the state) and of the key.
#[derive(Clone, Copy)]
struct Heads {
    q: usize,
    kv: usize,
    k: usize,
}

/// The sizes of a test.
#[derive(Clone, Copy)]
struct Sizes {
    batch: usize,
    heads: Heads,
    seq: usize,
    dk: usize,
    dv: usize,
}

/// The inputs of a test, the query, key and value of `(B, H, T, D)`, decay of `(B, H_kv, T[, d_k])` and β of
/// `(B, H_kv, T)`.
struct Case<'a> {
    rule: &'a str,
    sizes: Sizes,
    scale: f32,
    query: &'a [f32],
    key: &'a [f32],
    value: &'a [f32],
    initial_state: Option<&'a [f32]>,
    decay: Option<&'a [f32]>,
    beta: Option<&'a [f32]>,
}

/// The original's `LinearAttentionGQAReference` (and `LinearAttentionReference`, its case of equal heads): the output
/// `(B, max(H_q, H_kv), T, d_v)` and the final state `(B, H_kv, d_k, d_v)`.
fn reference(c: &Case<'_>) -> (Vec<f32>, Vec<f32>) {
    let Sizes { batch, heads, seq, dk, dv } = c.sizes;
    let decay_broadcast_dk = c.decay.is_some_and(|d| d.len() == batch * heads.kv * seq);
    let kv_per_k_head = heads.kv / heads.k;
    let inverse_gqa = heads.q < heads.kv;
    let heads_per_group = if inverse_gqa { 0 } else { heads.q / heads.kv };
    let out_heads = heads.q.max(heads.kv);
    let mut state =
        c.initial_state.map_or_else(|| vec![0.0; batch * heads.kv * dk * dv], <[f32]>::to_vec);
    let mut output = vec![0.0f32; batch * out_heads * seq * dv];
    for b in 0..batch {
        for kv_h in 0..heads.kv {
            let k_head = kv_h / kv_per_k_head;
            let so = |k: usize, v: usize| ((b * heads.kv + kv_h) * dk + k) * dv + v;
            for t in 0..seq {
                let k_base = ((b * heads.k + k_head) * seq + t) * dk;
                let k_vec = &c.key[k_base..k_base + dk];
                let v_base = ((b * heads.kv + kv_h) * seq + t) * dv;
                let v_vec = &c.value[v_base..v_base + dv];
                if has_decay(c.rule) {
                    let decay = c.decay.expect("decay of the test");
                    for k in 0..dk {
                        let idx = (b * heads.kv + kv_h) * seq + t;
                        let exp_g = if decay_broadcast_dk {
                            decay[idx].exp()
                        } else {
                            decay[idx * dk + k].exp()
                        };
                        for v in 0..dv {
                            state[so(k, v)] *= exp_g;
                        }
                    }
                }
                if has_beta(c.rule) {
                    let mut retrieved = vec![0.0f32; dv];
                    for (v, r) in retrieved.iter_mut().enumerate() {
                        for (k, &kv) in k_vec.iter().enumerate() {
                            *r += state[so(k, v)] * kv;
                        }
                    }
                    let beta_val =
                        c.beta.expect("beta of the test")[(b * heads.kv + kv_h) * seq + t];
                    let delta: Vec<f32> =
                        v_vec.iter().zip(&retrieved).map(|(&v, &r)| beta_val * (v - r)).collect();
                    for (k, &kv) in k_vec.iter().enumerate() {
                        for (v, &dl) in delta.iter().enumerate() {
                            state[so(k, v)] += kv * dl;
                        }
                    }
                } else {
                    for (k, &kv) in k_vec.iter().enumerate() {
                        for (v, &vv) in v_vec.iter().enumerate() {
                            state[so(k, v)] += kv * vv;
                        }
                    }
                }
                let groups: Vec<(usize, usize)> = if inverse_gqa {
                    vec![(kv_h * heads.q / heads.kv, kv_h)]
                } else {
                    (0..heads_per_group)
                        .map(|g| (kv_h * heads_per_group + g, kv_h * heads_per_group + g))
                        .collect()
                };
                for (q_h, out_h) in groups {
                    let q_base = ((b * heads.q + q_h) * seq + t) * dk;
                    for v in 0..dv {
                        let mut sum = 0.0f32;
                        for k in 0..dk {
                            sum += state[so(k, v)] * c.query[q_base + k];
                        }
                        output[((b * out_heads + out_h) * seq + t) * dv + v] = c.scale * sum;
                    }
                }
            }
        }
    }
    (output, state)
}

/// The original's `PackBHTD_to_BTHD`.
fn pack_bhtd_to_bthd(data: &[f32], b_n: usize, h_n: usize, t_n: usize, d_n: usize) -> Vec<f32> {
    let mut packed = vec![0.0f32; b_n * t_n * h_n * d_n];
    for b in 0..b_n {
        for h in 0..h_n {
            for t in 0..t_n {
                for d in 0..d_n {
                    packed[(b * t_n + t) * (h_n * d_n) + h * d_n + d] =
                        data[((b * h_n + h) * t_n + t) * d_n + d];
                }
            }
        }
    }
    packed
}

/// The original's `TransposeBHT_to_BTH`.
fn transpose_bht_to_bth(data: &[f32], b_n: usize, h_n: usize, t_n: usize) -> Vec<f32> {
    pack_bhtd_to_bthd(data, b_n, h_n, t_n, 1)
}

/// The original's `RunLinearAttentionGQATest` (and `RunLinearAttentionTest`, its case of equal heads).
fn run_linear_attention_test(c: &Case<'_>) {
    let Sizes { batch, heads, seq, dk, dv } = c.sizes;
    let (expected_output, expected_state) = reference(c);
    let decay_broadcast_dk = c.decay.is_some_and(|d| d.len() == batch * heads.kv * seq);
    let out_heads = heads.q.max(heads.kv);

    let mut tester = OpTester::with_domain(LINEAR_ATTENTION, CONTRIB_VERSION, ONNX_DOMAIN_CONTRIB);
    tester.add_attribute_string("update_rule", c.rule);
    tester.add_attribute_float("scale", c.scale);
    tester.add_attribute_int("q_num_heads", heads.q as i64);
    tester.add_attribute_int("kv_num_heads", heads.kv as i64);
    tester.add_input::<f32>(
        &[batch, seq, heads.q * dk],
        &pack_bhtd_to_bthd(c.query, batch, heads.q, seq, dk),
    );
    tester.add_input::<f32>(
        &[batch, seq, heads.k * dk],
        &pack_bhtd_to_bthd(c.key, batch, heads.k, seq, dk),
    );
    tester.add_input::<f32>(
        &[batch, seq, heads.kv * dv],
        &pack_bhtd_to_bthd(c.value, batch, heads.kv, seq, dv),
    );
    match c.initial_state {
        Some(state) => tester.add_input::<f32>(&[batch, heads.kv, dk, dv], state),
        None => tester.add_optional_input_edge::<f32>(),
    };
    match c.decay {
        Some(decay) if decay_broadcast_dk => tester.add_input::<f32>(
            &[batch, seq, heads.kv],
            &transpose_bht_to_bth(decay, batch, heads.kv, seq),
        ),
        Some(decay) => tester.add_input::<f32>(
            &[batch, seq, heads.kv * dk],
            &pack_bhtd_to_bthd(decay, batch, heads.kv, seq, dk),
        ),
        None => tester.add_optional_input_edge::<f32>(),
    };
    match c.beta {
        Some(beta) => tester.add_input::<f32>(
            &[batch, seq, heads.kv],
            &transpose_bht_to_bth(beta, batch, heads.kv, seq),
        ),
        None => tester.add_optional_input_edge::<f32>(),
    };
    tester.add_output::<f32>(
        &[batch, seq, out_heads * dv],
        &pack_bhtd_to_bthd(&expected_output, batch, out_heads, seq, dv),
    );
    tester.add_output::<f32>(&[batch, heads.kv, dk, dv], &expected_state);
    tester.set_output_abs_err(TOLERANCE).set_output_rel_err(TOLERANCE);
    tester.run();
}

fn mha(batch: usize, h: usize, seq: usize, dk: usize, dv: usize) -> Sizes {
    Sizes { batch, heads: Heads { q: h, kv: h, k: h }, seq, dk, dv }
}

fn default_scale(dk: usize) -> f32 {
    1.0 / (dk as f32).sqrt()
}

/// `amplitude · f(i · rate + phase)` for `i` in `0..n`, the original's fills of its larger cases.
fn wave(n: usize, amplitude: f32, f: fn(f32) -> f32, rate: f32, phase: f32) -> Vec<f32> {
    (0..n).map(|i| amplitude * f(i as f32 * rate + phase)).collect()
}

/// `base − amplitude · |sin(i · rate)|`, the original's decays.
fn decay_wave(n: usize, base: f32, amplitude: f32, rate: f32) -> Vec<f32> {
    (0..n).map(|i| base - amplitude * (i as f32 * rate).sin().abs()).collect()
}

const Q4: [f32; 4] = [1.0, 0.0, 0.5, -0.5];
const K4: [f32; 4] = [0.5, 0.5, 0.0, 1.0];
const V4: [f32; 4] = [1.0, 2.0, 3.0, 4.0];
const Q12: [f32; 12] = [1.0, 0.0, 0.5, -0.5, 0.5, 1.0, -0.5, 0.0, 0.0, -1.0, 1.0, 0.5];
const K12: [f32; 12] = [0.5, 0.5, 0.0, 1.0, 1.0, 0.0, 1.0, 0.5, -0.5, 1.0, 0.5, 0.0];
const V12: [f32; 12] = [1.0, 2.0, 3.0, 4.0, 2.0, 1.0, 0.0, 3.0, 3.0, 0.0, 1.0, 2.0];
const DECAY4: [f32; 4] = [-0.1, -0.2, -0.05, -0.15];
const DECAY12: [f32; 12] =
    [-0.1, -0.2, -0.05, -0.15, -0.2, -0.1, -0.3, -0.05, -0.05, -0.15, -0.1, -0.2];

fn run_small(
    rule: &str,
    sizes: Sizes,
    qkv: (&[f32], &[f32], &[f32]),
    gates: (Option<&[f32]>, Option<&[f32]>, Option<&[f32]>),
) {
    let (initial_state, decay, beta) = gates;
    run_linear_attention_test(&Case {
        rule,
        sizes,
        scale: default_scale(sizes.dk),
        query: qkv.0,
        key: qkv.1,
        value: qkv.2,
        initial_state,
        decay,
        beta,
    });
}

/// The original's `RejectsQNumHeadsOverflow` and `RejectsKvNumHeadsOverflow` (fix between 1.29.0 and 1.31.1, 026
/// T338): a head count past int is refused at kernel creation.
fn rejects_num_heads_overflow(q_num_heads: i64, kv_num_heads: i64, message: &str) {
    let mut tester = OpTester::with_domain("LinearAttention", 1, ONNX_DOMAIN_CONTRIB);
    tester.add_attribute_string("update_rule", "linear");
    tester.add_attribute_float("scale", 1.0);
    tester.add_attribute_int("q_num_heads", q_num_heads);
    tester.add_attribute_int("kv_num_heads", kv_num_heads);
    for _ in 0..3 {
        tester.add_input::<f32>(&[1, 1, 0], &[]);
    }
    for _ in 0..3 {
        tester.add_optional_input_edge::<f32>();
    }
    tester.add_output::<f32>(&[1, 1, 0], &[]);
    tester.add_output::<f32>(&[1, kv_num_heads as usize, 0, 0], &[]);
    tester.run_expect_failure(message);
}

// ContribOpLinearAttentionTest.RejectsQNumHeadsOverflow
#[test]
fn rejects_q_num_heads_overflow() {
    rejects_num_heads_overflow(1 << 32, 1, "q_num_heads must be an integer in [1, INT_MAX]");
}

// ContribOpLinearAttentionTest.RejectsKvNumHeadsOverflow
#[test]
fn rejects_kv_num_heads_overflow() {
    rejects_num_heads_overflow(1, 1 << 32, "kv_num_heads must be an integer in [1, INT_MAX]");
}

#[test]
fn linear_rule_single_token() {
    run_small(LINEAR, mha(1, 1, 1, 4, 4), (&Q4, &K4, &V4), (None, None, None));
}

#[test]
fn linear_rule_multi_token() {
    run_small(LINEAR, mha(1, 1, 3, 4, 4), (&Q12, &K12, &V12), (None, None, None));
}

#[test]
fn linear_rule_with_initial_state() {
    // Non-zero initial state
    let initial_state = vec![0.1f32; 16];
    run_small(
        LINEAR,
        mha(1, 1, 2, 4, 4),
        (&Q12[..8], &K12[..8], &V12[..8]),
        (Some(&initial_state), None, None),
    );
}

#[test]
fn gated_rule_single_token() {
    // Initial state (needed to see decay effect)
    let initial_state = vec![1.0f32; 16];
    run_small(
        GATED,
        mha(1, 1, 1, 4, 4),
        (&Q4, &K4, &V4),
        (Some(&initial_state), Some(&DECAY4), None),
    );
}

#[test]
fn gated_rule_multi_token() {
    let initial_state = vec![0.5f32; 16];
    run_small(
        GATED,
        mha(1, 1, 3, 4, 4),
        (&Q12, &K12, &V12),
        (Some(&initial_state), Some(&DECAY12), None),
    );
}

#[test]
fn delta_rule_single_token() {
    let initial_state = vec![0.5f32; 16];
    run_small(
        DELTA,
        mha(1, 1, 1, 4, 4),
        (&Q4, &K4, &V4),
        (Some(&initial_state), None, Some(&[0.8])),
    );
}

#[test]
fn delta_rule_multi_token() {
    run_small(DELTA, mha(1, 1, 3, 4, 4), (&Q12, &K12, &V12), (None, None, Some(&[0.8, 0.6, 0.9])));
}

#[test]
fn gated_delta_rule_single_token() {
    let initial_state = vec![1.0f32; 16];
    run_small(
        GATED_DELTA,
        mha(1, 1, 1, 4, 4),
        (&Q4, &K4, &V4),
        (Some(&initial_state), Some(&DECAY4), Some(&[0.8])),
    );
}

#[test]
fn gated_delta_rule_multi_token() {
    let initial_state = vec![0.5f32; 16];
    run_small(
        GATED_DELTA,
        mha(1, 1, 3, 4, 4),
        (&Q12, &K12, &V12),
        (Some(&initial_state), Some(&DECAY12), Some(&[0.8, 0.6, 0.9])),
    );
}

#[test]
fn gated_rule_broadcast_decay() {
    // Decay shape: (B, H, T) = (1, 1, 3) — one scalar per token
    let initial_state = vec![0.5f32; 16];
    run_small(
        GATED,
        mha(1, 1, 3, 4, 4),
        (&Q12, &K12, &V12),
        (Some(&initial_state), Some(&[-0.1, -0.2, -0.05]), None),
    );
}

#[test]
fn gated_delta_rule_broadcast_decay() {
    let initial_state = vec![0.5f32; 16];
    run_small(
        GATED_DELTA,
        mha(1, 1, 3, 4, 4),
        (&Q12, &K12, &V12),
        (Some(&initial_state), Some(&[-0.1, -0.2, -0.05]), Some(&[0.8, 0.6, 0.9])),
    );
}

#[test]
fn linear_rule_multi_batch_multi_head() {
    let n = 2 * 2 * 2 * 4;
    let query = wave(n, 1.0, f32::sin, 0.3, 0.0);
    let key = wave(n, 1.0, f32::cos, 0.5, 0.0);
    let value = wave(n, 1.0, f32::sin, 0.7, 1.0);
    run_small(LINEAR, mha(2, 2, 2, 4, 4), (&query, &key, &value), (None, None, None));
}

#[test]
fn gated_delta_rule_multi_batch_multi_head() {
    let n = 2 * 2 * 2 * 4;
    let query = wave(n, 1.0, f32::sin, 0.3, 0.0);
    let key = wave(n, 1.0, f32::cos, 0.5, 0.0);
    let decay: Vec<f32> = (0..n).map(|i| -0.1 - 0.1 * (i as f32 * 0.2).sin()).collect();
    let value = wave(n, 1.0, f32::sin, 0.7, 1.0);
    let beta: Vec<f32> = (0..8).map(|i| 0.5 + 0.3 * (i as f32).sin()).collect();
    let initial_state = vec![0.1f32; 2 * 2 * 4 * 4];
    run_small(
        GATED_DELTA,
        mha(2, 2, 2, 4, 4),
        (&query, &key, &value),
        (Some(&initial_state), Some(&decay), Some(&beta)),
    );
}

/// The original's `LinearRule_DefaultScale`: no `scale` attribute, which gives `1/√d_k`.
#[test]
fn linear_rule_default_scale() {
    let c = Case {
        rule: LINEAR,
        sizes: mha(1, 1, 1, 4, 4),
        scale: default_scale(4),
        query: &Q4,
        key: &K4,
        value: &V4,
        initial_state: None,
        decay: None,
        beta: None,
    };
    let (expected_output, expected_state) = reference(&c);
    let mut tester = OpTester::with_domain(LINEAR_ATTENTION, CONTRIB_VERSION, ONNX_DOMAIN_CONTRIB);
    tester.add_attribute_string("update_rule", LINEAR);
    tester.add_attribute_int("q_num_heads", 1);
    tester.add_attribute_int("kv_num_heads", 1);
    tester.add_input::<f32>(&[1, 1, 4], &Q4);
    tester.add_input::<f32>(&[1, 1, 4], &K4);
    tester.add_input::<f32>(&[1, 1, 4], &V4);
    tester.add_optional_input_edge::<f32>();
    tester.add_optional_input_edge::<f32>();
    tester.add_optional_input_edge::<f32>();
    tester.add_output::<f32>(&[1, 1, 4], &expected_output);
    tester.add_output::<f32>(&[1, 1, 4, 4], &expected_state);
    tester.set_output_abs_err(TOLERANCE).set_output_rel_err(TOLERANCE);
    tester.run();
}

/// A case of the original whose query, key and value are waves, with a decay per key dimension or per head and a β
/// of `0.5 + 0.3 · sin(i · rate)`.
struct WaveCase {
    rule: &'static str,
    sizes: Sizes,
    amplitude: f32,
    rates: [f32; 3],
    value_phase: f32,
    /// `(base, amplitude, rate, per key dimension)` of the decay.
    decay: Option<(f32, f32, f32, bool)>,
    /// `(base, amplitude, rate)` of β.
    beta: Option<(f32, f32, f32)>,
    initial_state: Option<f32>,
}

fn run_wave(w: &WaveCase) {
    let Sizes { batch, heads, seq, dk, dv } = w.sizes;
    let query = wave(batch * heads.q * seq * dk, w.amplitude, f32::sin, w.rates[0], 0.0);
    let key = wave(batch * heads.k * seq * dk, w.amplitude, f32::cos, w.rates[1], 0.0);
    let value = wave(batch * heads.kv * seq * dv, w.amplitude, f32::sin, w.rates[2], w.value_phase);
    let decay = w.decay.map(|(base, amplitude, rate, per_dim)| {
        decay_wave(batch * heads.kv * seq * if per_dim { dk } else { 1 }, base, amplitude, rate)
    });
    let beta = w.beta.map(|(base, amplitude, rate)| {
        (0..batch * heads.kv * seq)
            .map(|i| base + amplitude * (i as f32 * rate).sin())
            .collect::<Vec<f32>>()
    });
    let initial_state = w.initial_state.map(|v| vec![v; batch * heads.kv * dk * dv]);
    run_linear_attention_test(&Case {
        rule: w.rule,
        sizes: w.sizes,
        scale: default_scale(dk),
        query: &query,
        key: &key,
        value: &value,
        initial_state: initial_state.as_deref(),
        decay: decay.as_deref(),
        beta: beta.as_deref(),
    });
}

/// The waves of the original's larger cases: query `0.1 sin(0.13 i)`, key `0.1 cos(0.17 i)`, value
/// `0.1 sin(0.23 i + 0.5)`.
const LARGER_RATES: [f32; 3] = [0.13, 0.17, 0.23];
/// The waves of the original's cases of model size: rates of 0.013, 0.017 and 0.023.
const MODEL_RATES: [f32; 3] = [0.013, 0.017, 0.023];
/// β of the original's larger cases, `0.5 + 0.3 sin(0.31 i)`.
const BETA_031: (f32, f32, f32) = (0.5, 0.3, 0.31);
/// The decay per key dimension of the original's larger cases, `−0.05 − 0.05 |sin(0.07 i)|`.
const DECAY_PER_DIM: (f32, f32, f32, bool) = (-0.05, 0.05, 0.07, true);
/// The decay per head of the original's grouped cases, `−0.1 − 0.05 |sin(0.3 i)|`.
const DECAY_PER_HEAD: (f32, f32, f32, bool) = (-0.1, 0.05, 0.3, false);

#[test]
fn gated_delta_rule_longer_sequence() {
    run_wave(&WaveCase {
        rule: GATED_DELTA,
        sizes: mha(1, 2, 16, 8, 8),
        amplitude: 0.1,
        rates: LARGER_RATES,
        value_phase: 0.5,
        decay: Some(DECAY_PER_DIM),
        beta: Some(BETA_031),
        initial_state: Some(0.01),
    });
}

// Test with Qwen3.5-like dimensions: dk=128, dv=128, broadcast decay
#[test]
fn gated_delta_rule_qwen35_like() {
    run_wave(&WaveCase {
        rule: GATED_DELTA,
        sizes: mha(1, 2, 8, 128, 128),
        amplitude: 0.05,
        rates: MODEL_RATES,
        value_phase: 0.5,
        decay: Some(DECAY_PER_HEAD),
        beta: Some(BETA_031),
        initial_state: Some(0.01),
    });
}

// Test with non-power-of-2 dk to trigger workgroup padding bug
#[test]
fn gated_delta_rule_non_power_of2_dk() {
    let sizes = mha(1, 1, 3, 3, 4);
    let query = wave(9, 0.5, f32::sin, 0.3, 0.0);
    let key = wave(9, 0.5, f32::cos, 0.5, 0.0);
    let value = wave(12, 0.5, f32::sin, 0.7, 1.0);
    let decay = decay_wave(3, -0.1, 0.05, 0.3);
    let beta: Vec<f32> = (0..3).map(|i| 0.5 + 0.3 * (i as f32 * 0.31).sin()).collect();
    let initial_state = vec![0.5f32; 12];
    run_small(
        GATED_DELTA,
        sizes,
        (&query, &key, &value),
        (Some(&initial_state), Some(&decay), Some(&beta)),
    );
}

#[test]
fn linear_rule_larger_dims() {
    run_wave(&WaveCase {
        rule: LINEAR,
        sizes: mha(1, 2, 4, 16, 64),
        amplitude: 0.1,
        rates: LARGER_RATES,
        value_phase: 0.5,
        decay: None,
        beta: None,
        initial_state: None,
    });
}

#[test]
fn gated_rule_larger_dims() {
    run_wave(&WaveCase {
        rule: GATED,
        sizes: mha(1, 2, 4, 32, 64),
        amplitude: 0.1,
        rates: LARGER_RATES,
        value_phase: 0.5,
        decay: Some(DECAY_PER_DIM),
        beta: None,
        initial_state: Some(0.01),
    });
}

#[test]
fn gated_delta_rule_larger_dims() {
    run_wave(&WaveCase {
        rule: GATED_DELTA,
        sizes: mha(2, 2, 4, 32, 64),
        amplitude: 0.1,
        rates: LARGER_RATES,
        value_phase: 0.5,
        decay: Some(DECAY_PER_DIM),
        beta: Some(BETA_031),
        initial_state: Some(0.01),
    });
}

fn gqa(q: usize, kv: usize, k: usize, seq: usize, dk: usize, dv: usize) -> Sizes {
    Sizes { batch: 1, heads: Heads { q, kv, k }, seq, dk, dv }
}

/// The waves of the original's small grouped cases: amplitude 0.5 and the rates of its larger cases.
fn small_gqa(
    rule: &'static str,
    sizes: Sizes,
    gated: bool,
    initial_state: Option<f32>,
) -> WaveCase {
    WaveCase {
        rule,
        sizes,
        amplitude: 0.5,
        rates: LARGER_RATES,
        value_phase: 0.5,
        decay: gated.then_some(DECAY_PER_HEAD),
        beta: gated.then_some(BETA_031),
        initial_state,
    }
}

// Small K-GQA: q=kv=4, n_k=2 → each K head serves 2 KV heads
#[test]
fn gated_delta_rule_kgqa_small() {
    run_wave(&small_gqa(GATED_DELTA, gqa(4, 4, 2, 3, 4, 4), true, Some(0.1)));
}

// Linear rule with K-GQA: q=kv=4, n_k=2
#[test]
fn linear_rule_kgqa() {
    run_wave(&small_gqa(LINEAR, gqa(4, 4, 2, 3, 4, 4), false, None));
}

// Qwen3.5 9B-like: q=kv=32, n_k=16 (K has half the heads), dk=128, dv=128, broadcast decay
#[test]
fn gated_delta_rule_qwen35_kgqa() {
    run_wave(&WaveCase {
        rule: GATED_DELTA,
        sizes: gqa(32, 32, 16, 4, 128, 128),
        amplitude: 0.05,
        rates: MODEL_RATES,
        value_phase: 0.5,
        decay: Some(DECAY_PER_HEAD),
        beta: Some(BETA_031),
        initial_state: Some(0.01),
    });
}

// Small inverse GQA: q=2, kv=4 → each Q head shared by 2 KV heads
#[test]
fn gated_delta_rule_inverse_gqa_small() {
    run_wave(&small_gqa(GATED_DELTA, gqa(2, 4, 4, 3, 4, 4), true, Some(0.1)));
}

// Linear rule with inverse GQA: q=2, kv=4
#[test]
fn linear_rule_inverse_gqa() {
    run_wave(&small_gqa(LINEAR, gqa(2, 4, 4, 3, 4, 4), false, None));
}

// Larger inverse GQA with K-head sharing: q=2, kv=8, n_k=4, dk=16, dv=64
#[test]
fn gated_delta_rule_inverse_gqa_larger_dims() {
    run_wave(&WaveCase {
        rule: GATED_DELTA,
        sizes: gqa(2, 8, 4, 4, 16, 64),
        amplitude: 0.1,
        rates: MODEL_RATES,
        value_phase: 0.5,
        decay: Some(DECAY_PER_HEAD),
        beta: Some(BETA_031),
        initial_state: Some(0.01),
    });
}

#[test]
fn linear_rule_multi_chunk() {
    run_wave(&WaveCase {
        rule: LINEAR,
        sizes: mha(1, 2, 200, 32, 64),
        amplitude: 0.1,
        rates: MODEL_RATES,
        value_phase: 0.5,
        decay: None,
        beta: None,
        initial_state: None,
    });
}

#[test]
fn gated_rule_multi_chunk_per_dim_decay() {
    run_wave(&WaveCase {
        rule: GATED,
        sizes: mha(1, 2, 150, 32, 64),
        amplitude: 0.1,
        rates: MODEL_RATES,
        value_phase: 0.5,
        decay: Some(DECAY_PER_DIM),
        beta: None,
        initial_state: Some(0.01),
    });
}

#[test]
fn delta_rule_multi_chunk() {
    run_wave(&WaveCase {
        rule: DELTA,
        sizes: mha(2, 2, 130, 32, 64),
        amplitude: 0.1,
        rates: MODEL_RATES,
        value_phase: 0.5,
        decay: None,
        beta: Some((0.5, 0.3, 0.031)),
        initial_state: None,
    });
}

#[test]
fn gated_delta_rule_multi_chunk_qwen35_like() {
    run_wave(&WaveCase {
        rule: GATED_DELTA,
        sizes: mha(1, 2, 192, 128, 128),
        amplitude: 0.05,
        rates: [0.0013, 0.0017, 0.0023],
        value_phase: 0.5,
        decay: Some((-0.1, 0.05, 0.03, false)),
        beta: Some((0.5, 0.3, 0.031)),
        initial_state: Some(0.01),
    });
}

#[test]
fn gated_delta_rule_multi_chunk_per_dim_decay() {
    run_wave(&WaveCase {
        rule: GATED_DELTA,
        sizes: mha(1, 3, 175, 64, 64),
        amplitude: 0.08,
        rates: [0.011, 0.019, 0.017],
        value_phase: 0.3,
        decay: Some((-0.04, 0.04, 0.05, true)),
        beta: Some((0.4, 0.4, 0.023)),
        initial_state: Some(0.005),
    });
}

/// The original's `RunStandardGQA`: two batches of ten tokens, the key with the heads of the values.
fn run_standard_gqa(rule: &'static str, q_h: usize, kv_h: usize, dk: usize, dv: usize) {
    run_wave(&WaveCase {
        rule,
        sizes: Sizes { batch: 2, heads: Heads { q: q_h, kv: kv_h, k: kv_h }, seq: 10, dk, dv },
        amplitude: 0.1,
        rates: MODEL_RATES,
        value_phase: 0.5,
        decay: has_decay(rule).then_some(DECAY_PER_HEAD),
        beta: has_beta(rule).then_some(BETA_031),
        initial_state: Some(0.01),
    });
}

#[test]
fn gated_delta_rule_standard_gqa_n2() {
    run_standard_gqa(GATED_DELTA, 4, 2, 32, 64);
}

#[test]
fn gated_delta_rule_standard_gqa_n4() {
    run_standard_gqa(GATED_DELTA, 8, 2, 32, 64);
}

#[test]
fn gated_delta_rule_standard_gqa_n8() {
    run_standard_gqa(GATED_DELTA, 16, 2, 32, 64);
}

#[test]
fn gated_delta_rule_standard_gqa_n16() {
    run_standard_gqa(GATED_DELTA, 16, 1, 32, 64);
}

#[test]
fn linear_rule_standard_gqa_n4() {
    run_standard_gqa(LINEAR, 8, 2, 32, 64);
}

#[test]
fn gated_delta_rule_standard_gqa_n4_dim128() {
    run_standard_gqa(GATED_DELTA, 8, 2, 128, 128);
}

// The state tensors grow linearly with state_window, so the schema caps it at 8.
#[test]
fn state_window_above_max_is_rejected() {
    let mut tester = OpTester::with_domain(LINEAR_ATTENTION, CONTRIB_VERSION, ONNX_DOMAIN_CONTRIB);
    tester.add_attribute_string("update_rule", LINEAR);
    tester.add_attribute_int("q_num_heads", 1);
    tester.add_attribute_int("kv_num_heads", 1);
    tester.add_attribute_int("state_window", 9);
    tester.add_input::<f32>(&[1, 1, 1], &[1.0]);
    tester.add_input::<f32>(&[1, 1, 1], &[1.0]);
    tester.add_input::<f32>(&[1, 1, 1], &[1.0]);
    tester.add_output::<f32>(&[1, 1, 1], &[1.0]);
    tester.add_output::<f32>(&[9, 1, 1, 1, 1], &[0.0; 9]);
    tester.run_expect_failure("state_window must be in [0, 8]");
}
