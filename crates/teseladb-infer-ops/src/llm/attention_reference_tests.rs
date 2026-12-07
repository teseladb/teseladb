//! Attention of the standard domain against a plain reference in double precision (026 T258): the translated tests
//! of the original keep tolerances that a wrong path can pass (a scale off by a few percent, the mask before the
//! softcap, a wrong key head of a group), so each path of the kernel (3D and 4D, grouped heads, past and present
//! state, float, boolean and causal masks, softcap, the four stages of the scores and `nonpad_kv_seqlen`) is run on
//! random data and compared element by element with the definition of the operator.

use teseladb_infer::tensor::Tensor;

use crate::tests::support::{OpTester, uniform};

/// The tolerance of the comparison: the kernel adds in float what the reference adds in double.
const TOLERANCE: f64 = 2e-5;
/// The value of a masked score in the kernel, the lowest float.
const LOWEST: f64 = f32::MIN as f64;

/// One case of the operator.
#[derive(Clone)]
struct Case {
    rank4: bool,
    batch: usize,
    q_heads: usize,
    kv_heads: usize,
    q_len: usize,
    kv_len: usize,
    past: usize,
    head: usize,
    v_head: usize,
    /// The float mask and its dimensions.
    float_mask: Option<(Vec<usize>, Vec<f32>)>,
    /// The boolean mask and its dimensions.
    bool_mask: Option<(Vec<usize>, Vec<bool>)>,
    causal: bool,
    scale: Option<f32>,
    softcap: f32,
    /// The stage of the scores the fourth output copies, `None` for no fourth output.
    qk_mode: Option<i64>,
    nonpad: Option<Vec<i64>>,
    threads: usize,
    /// Whether the node has the outputs of the present state.
    present: bool,
}

impl Case {
    fn new(rank4: bool, (batch, q_heads, kv_heads): (usize, usize, usize)) -> Case {
        Case {
            rank4,
            batch,
            q_heads,
            kv_heads,
            q_len: 3,
            kv_len: 5,
            past: 0,
            head: 8,
            v_head: 6,
            float_mask: None,
            bool_mask: None,
            causal: false,
            scale: None,
            softcap: 0.0,
            qk_mode: None,
            nonpad: None,
            threads: 1,
            present: true,
        }
    }

    fn total(&self) -> usize {
        self.past + self.kv_len
    }
}

/// The value at `index` of a mask of `dims` broadcast to `(B, N, S, T)`.
fn broadcast<T: Copy>(
    dims: &[usize],
    values: &[T],
    (b, n, s, t): (usize, usize, usize, usize),
) -> T {
    let full = [b, n, s, t];
    let lead = 4 - dims.len();
    let mut at = 0;
    for (axis, &d) in dims.iter().enumerate() {
        let i = if d == 1 { 0 } else { full[lead + axis] };
        at = at * d + i;
    }
    values[at]
}

/// Element `[b, h, row, col]` of a tensor in the 4D layout `(B, N, R, C)` or the 3D one `(B, R, N × C)`.
fn at(
    data: &[f32],
    rank4: bool,
    (heads, rows, cols): (usize, usize, usize),
    idx: [usize; 4],
) -> f64 {
    let [b, h, r, c] = idx;
    let i = if rank4 {
        ((b * heads + h) * rows + r) * cols + c
    } else {
        ((b * rows + r) * heads + h) * cols + c
    };
    f64::from(data[i])
}

/// The data of a case: Q, K, V and the past keys and values.
struct Data {
    q: Vec<f32>,
    k: Vec<f32>,
    v: Vec<f32>,
    past_key: Vec<f32>,
    past_value: Vec<f32>,
}

fn data(c: &Case, seed: u64) -> Data {
    let (b, s, l, p) = (c.batch, c.q_len, c.kv_len, c.past);
    Data {
        q: uniform(seed, b * c.q_heads * s * c.head, -1.0, 1.0),
        k: uniform(seed + 1, b * c.kv_heads * l * c.head, -1.0, 1.0),
        v: uniform(seed + 2, b * c.kv_heads * l * c.v_head, -1.0, 1.0),
        past_key: uniform(seed + 3, b * c.kv_heads * p * c.head, -1.0, 1.0),
        past_value: uniform(seed + 4, b * c.kv_heads * p * c.v_head, -1.0, 1.0),
    }
}

/// Key `t` of head `h` of batch entry `b`, element `e`: the past ones first.
fn key_or_value(c: &Case, d: &[f32], past: &[f32], width: usize, [b, h, t, e]: [usize; 4]) -> f64 {
    if t < c.past {
        return f64::from(past[((b * c.kv_heads + h) * c.past + t) * width + e]);
    }
    at(d, c.rank4, (c.kv_heads, c.kv_len, width), [b, h, t - c.past, e])
}

/// The reference: the output `(B, N_q, S, H_v)` and the scores `(B, N_q, S, T)` at the stage of the case's mode.
fn reference(c: &Case, d: &Data) -> (Vec<f64>, Vec<f64>) {
    let (s, t) = (c.q_len, c.total());
    let scale = c.scale.map_or(1.0 / (c.head as f64).sqrt(), f64::from);
    let causal = c.causal && if c.nonpad.is_some() { s > 1 } else { !(s == 1 && c.past > 0) };
    let mut y = Vec::new();
    let mut stage = Vec::new();
    for b in 0..c.batch {
        for h in 0..c.q_heads {
            let hk = h * c.kv_heads / c.q_heads;
            for row in 0..s {
                let mut scores = vec![0.0f64; t];
                let mut masked = vec![false; t];
                let valid = c.nonpad.as_ref().map(|n| n[b] as usize);
                for (col, score) in scores.iter_mut().enumerate() {
                    let dot: f64 = (0..c.head)
                        .map(|e| {
                            at(&d.q, c.rank4, (c.q_heads, s, c.head), [b, h, row, e])
                                * key_or_value(c, &d.k, &d.past_key, c.head, [b, hk, col, e])
                        })
                        .sum();
                    *score = scale * dot;
                    let raw = *score;
                    if c.softcap > 0.0 {
                        let cap = f64::from(c.softcap);
                        *score = cap * (*score / cap).tanh();
                    }
                    if c.qk_mode == Some(0) {
                        stage.push(raw);
                    } else if c.qk_mode == Some(1) {
                        stage.push(*score);
                    }
                    let shape = (b, h, row, col);
                    // The value of the mask: the lowest float past the causal frontier shared by the batch (without
                    // valid lengths), else the float mask, else the boolean one as 0 or the lowest float.
                    let mask = if causal && valid.is_none() && col > c.past + row {
                        Some(LOWEST)
                    } else if let Some((dims, values)) = &c.float_mask {
                        Some(f64::from(broadcast(dims, values, shape)))
                    } else {
                        c.bool_mask.as_ref().map(|(dims, values)| {
                            if broadcast(dims, values, shape) { 0.0 } else { LOWEST }
                        })
                    };
                    if let Some(m) = mask {
                        masked[col] = m == LOWEST || m == f64::NEG_INFINITY;
                        *score += m;
                    }
                    // The valid length, with the causal frontier at the bottom right.
                    if let Some(v) = valid {
                        let frontier =
                            if causal { v.min((row + v + 1).saturating_sub(s)) } else { v };
                        if col >= frontier {
                            masked[col] = true;
                            *score = LOWEST;
                        }
                    }
                    if c.qk_mode == Some(2) {
                        stage.push(*score);
                    }
                }
                let probs = if masked.iter().all(|&m| m) {
                    vec![0.0; t]
                } else {
                    let max = scores.iter().zip(&masked).filter(|(_, m)| !**m).map(|(x, _)| *x);
                    let max = max.fold(f64::NEG_INFINITY, f64::max);
                    let e: Vec<f64> = scores
                        .iter()
                        .zip(&masked)
                        .map(|(x, m)| if *m { 0.0 } else { (x - max).exp() })
                        .collect();
                    let sum: f64 = e.iter().sum();
                    e.iter().map(|x| x / sum).collect()
                };
                if c.qk_mode == Some(3) {
                    stage.extend(&probs);
                }
                for e in 0..c.v_head {
                    let sum: f64 = (0..t)
                        .map(|col| {
                            probs[col]
                                * key_or_value(c, &d.v, &d.past_value, c.v_head, [b, hk, col, e])
                        })
                        .sum();
                    y.push(sum);
                }
            }
        }
    }
    (y, stage)
}

/// Runs the kernel on a case and gives its output in the layout `(B, N_q, S, H_v)` and its outputs after the first.
fn run(c: &Case, d: &Data) -> (Vec<f64>, Vec<Tensor<'static>>) {
    let opset = if c.nonpad.is_some() { 24 } else { 23 };
    let mut test = OpTester::with_opset("Attention", opset);
    test.set_threads(c.threads);
    if c.causal {
        test.add_attribute_int("is_causal", 1);
    }
    if let Some(scale) = c.scale {
        test.add_attribute_float("scale", scale);
    }
    if c.softcap > 0.0 {
        test.add_attribute_float("softcap", c.softcap);
    }
    if let Some(mode) = c.qk_mode {
        test.add_attribute_int("qk_matmul_output_mode", mode);
    }
    let (b, s, l, p, t) = (c.batch, c.q_len, c.kv_len, c.past, c.total());
    let (qn, kvn, h, hv) = (c.q_heads, c.kv_heads, c.head, c.v_head);
    if c.rank4 {
        test.add_input::<f32>(&[b, qn, s, h], &d.q);
        test.add_input::<f32>(&[b, kvn, l, h], &d.k);
        test.add_input::<f32>(&[b, kvn, l, hv], &d.v);
    } else {
        test.add_attribute_int("q_num_heads", qn as i64);
        test.add_attribute_int("kv_num_heads", kvn as i64);
        test.add_input::<f32>(&[b, s, qn * h], &d.q);
        test.add_input::<f32>(&[b, l, kvn * h], &d.k);
        test.add_input::<f32>(&[b, l, kvn * hv], &d.v);
    }
    match (&c.float_mask, &c.bool_mask) {
        (Some((dims, values)), _) => test.add_input::<f32>(dims, values),
        (None, Some((dims, values))) => test.add_input::<bool>(dims, values),
        (None, None) => test.add_optional_input_edge::<bool>(),
    };
    if p > 0 {
        test.add_input::<f32>(&[b, kvn, p, h], &d.past_key);
        test.add_input::<f32>(&[b, kvn, p, hv], &d.past_value);
    } else {
        test.add_optional_input_edge::<f32>();
        test.add_optional_input_edge::<f32>();
    }
    if let Some(nonpad) = &c.nonpad {
        test.add_input::<i64>(&[b], nonpad);
    }
    let y_dims = if c.rank4 { vec![b, qn, s, hv] } else { vec![b, s, qn * hv] };
    test.add_output::<f32>(&y_dims, &vec![0.0; b * qn * s * hv]);
    if c.present {
        test.add_output::<f32>(&[b, kvn, t, h], &vec![0.0; b * kvn * t * h]);
        test.add_output::<f32>(&[b, kvn, t, hv], &vec![0.0; b * kvn * t * hv]);
    } else {
        test.add_optional_output_edge::<f32>();
        test.add_optional_output_edge::<f32>();
    }
    if c.qk_mode.is_some() {
        test.add_output::<f32>(&[b, qn, s, t], &vec![0.0; b * qn * s * t]);
    }
    let mut outputs = test.outputs().expect("the kernel runs");
    let rest = outputs.split_off(1);
    let y = outputs[0].to_vec::<f32>().expect("float output");
    let mut ordered = Vec::new();
    for bi in 0..b {
        for hi in 0..qn {
            for row in 0..s {
                for e in 0..hv {
                    ordered.push(at(&y, c.rank4, (qn, s, hv), [bi, hi, row, e]));
                }
            }
        }
    }
    (ordered, rest)
}

fn assert_close(label: &str, have: &[f64], want: &[f64]) {
    assert_eq!(have.len(), want.len(), "{label}: length");
    for (i, (h, w)) in have.iter().zip(want).enumerate() {
        // Minus infinity, from a mask, is only equal to itself.
        let close = h == w || (h - w).abs() <= TOLERANCE + TOLERANCE * w.abs();
        assert!(close, "{label}: element {i} is {h}, expected {w}");
    }
}

/// Runs a case on random data and compares the output, the present state and the scores with the reference.
fn check(label: &str, c: &Case, seed: u64) {
    let d = data(c, seed);
    let (want_y, want_stage) = reference(c, &d);
    let (have_y, rest) = run(c, &d);
    assert_close(label, &have_y, &want_y);
    let floats = |t: &Tensor<'_>| -> Vec<f64> {
        t.to_vec::<f32>().expect("float output").into_iter().map(f64::from).collect()
    };
    let mut present_key = Vec::new();
    let mut present_value = Vec::new();
    for b in 0..c.batch {
        for h in 0..c.kv_heads {
            for t in 0..c.total() {
                (0..c.head).for_each(|e| {
                    present_key.push(key_or_value(c, &d.k, &d.past_key, c.head, [b, h, t, e]));
                });
                (0..c.v_head).for_each(|e| {
                    present_value.push(key_or_value(
                        c,
                        &d.v,
                        &d.past_value,
                        c.v_head,
                        [b, h, t, e],
                    ));
                });
            }
        }
    }
    let mut rest = rest.iter();
    if c.present {
        let pk = rest.next().expect("present_key");
        assert_close(&format!("{label}: present_key"), &floats(pk), &present_key);
        let pv = rest.next().expect("present_value");
        assert_close(&format!("{label}: present_value"), &floats(pv), &present_value);
    }
    if c.qk_mode.is_some() {
        let qk = rest.next().expect("scores");
        assert_close(&format!("{label}: scores"), &floats(qk), &want_stage);
    }
}

#[test]
fn plain_and_grouped_heads_match_the_reference_in_both_layouts() {
    for rank4 in [true, false] {
        for heads in [(2, 3, 3), (2, 4, 2), (1, 4, 1)] {
            let mut c = Case::new(rank4, heads);
            check(&format!("{heads:?} rank4={rank4}"), &c, 11);
            c.threads = 3;
            check(&format!("{heads:?} rank4={rank4} threads"), &c, 12);
            c.scale = Some(0.3);
            check(&format!("{heads:?} rank4={rank4} scale"), &c, 13);
            // Without the present state the keys and values are read in place, strided in the 3D layout.
            c.present = false;
            check(&format!("{heads:?} rank4={rank4} no present"), &c, 14);
        }
    }
}

#[test]
fn past_state_and_causal_masks_match_the_reference() {
    for rank4 in [true, false] {
        let mut c = Case::new(rank4, (2, 4, 2));
        c.past = 4;
        check("past", &c, 21);
        c.causal = true;
        check("past causal", &c, 22);
        c.q_len = 1;
        check("decode causal", &c, 23);
        let mut c = Case::new(rank4, (2, 2, 2));
        c.causal = true;
        check("causal no past", &c, 24);
    }
}

#[test]
fn float_and_boolean_masks_with_broadcast_match_the_reference() {
    let mut c = Case::new(true, (2, 4, 2));
    c.past = 2;
    let t = c.total();
    let shapes = [vec![3, t], vec![4, 3, t], vec![1, 4, 3, t], vec![2, 1, 3, t], vec![2, 4, 3, t]];
    for (i, dims) in shapes.iter().enumerate() {
        let n: usize = dims.iter().product();
        let mut values = uniform(31 + i as u64, n, -2.0, 2.0);
        values[1] = f32::NEG_INFINITY;
        values[n - 1] = f32::MIN;
        c.float_mask = Some((dims.clone(), values.clone()));
        c.bool_mask = None;
        check(&format!("float {dims:?}"), &c, 32);
        c.causal = true;
        check(&format!("float causal {dims:?}"), &c, 33);
        c.causal = false;
        c.float_mask = None;
        let keep: Vec<bool> = values.iter().map(|&x| x > -0.5).collect();
        c.bool_mask = Some((dims.clone(), keep));
        check(&format!("bool {dims:?}"), &c, 34);
    }
    // A row of the mask with every key masked gives zeros.
    let mut c = Case::new(false, (1, 2, 2));
    let mut keep = vec![true; 3 * c.total()];
    keep[c.total()..2 * c.total()].fill(false);
    c.bool_mask = Some((vec![3, c.total()], keep));
    check("fully masked row", &c, 35);
}

#[test]
fn softcap_and_every_stage_of_the_scores_match_the_reference() {
    for rank4 in [true, false] {
        for mode in 0..4 {
            let mut c = Case::new(rank4, (2, 4, 2));
            c.past = 2;
            c.qk_mode = Some(mode);
            let t = c.total();
            let mut values = uniform(41, 3 * t, -1.0, 1.0);
            values[2] = f32::NEG_INFINITY;
            c.float_mask = Some((vec![3, t], values));
            check(&format!("mode {mode} rank4={rank4}"), &c, 42);
            c.softcap = 0.5;
            check(&format!("mode {mode} softcap rank4={rank4}"), &c, 43);
            c.causal = true;
            check(&format!("mode {mode} softcap causal rank4={rank4}"), &c, 44);
        }
    }
}

#[test]
fn heads_split_over_threads_give_the_bits_of_one_thread() {
    // Heads large enough that the job's threads take them in several blocks.
    for rank4 in [true, false] {
        let mut c = Case::new(rank4, (2, 8, 4));
        (c.q_len, c.kv_len, c.past, c.head, c.v_head) = (32, 64, 16, 64, 32);
        c.qk_mode = Some(1);
        c.float_mask = Some((vec![32, 80], uniform(61, 32 * 80, -1.0, 1.0)));
        let d = data(&c, 62);
        let bits = |threads: usize| {
            let (y, rest) = run(&Case { threads, ..c.clone() }, &d);
            let mut all: Vec<u64> = y.iter().map(|x| x.to_bits()).collect();
            for t in &rest {
                all.extend(t.to_vec::<f32>().unwrap().iter().map(|x| u64::from(x.to_bits())));
            }
            all
        };
        let one = bits(1);
        for threads in [2, 4, 7] {
            assert_eq!(bits(threads), one, "rank4={rank4} threads={threads}");
        }
    }
}

/// A first node of `(1, 2, 3, 8)` with `attrs`, a past of 2 when `past` is set, and the outputs `outputs` names.
fn refusal(attrs: &[(&str, f32)], past: bool, outputs: [bool; 3], message: &str) {
    let mut test = OpTester::with_opset("Attention", 23);
    for (name, value) in attrs {
        if name.starts_with("qk") {
            test.add_attribute_int(name, *value as i64);
        } else {
            test.add_attribute_float(name, *value);
        }
    }
    for seed in 1..=3 {
        test.add_input::<f32>(&[1, 2, 3, 8], &uniform(seed, 48, -1.0, 1.0));
    }
    test.add_optional_input_edge::<bool>();
    if past {
        test.add_input::<f32>(&[1, 2, 2, 8], &uniform(4, 32, -1.0, 1.0));
        test.add_input::<f32>(&[1, 2, 2, 8], &uniform(5, 32, -1.0, 1.0));
    }
    test.add_output::<f32>(&[1], &[0.0]);
    for wanted in outputs {
        if wanted {
            test.add_output::<f32>(&[1], &[0.0]);
        } else {
            test.add_optional_output_edge::<f32>();
        }
    }
    test.run_expect_failure(message);
}

#[test]
fn refuses_an_unknown_stage_a_scale_below_zero_and_a_past_without_its_present() {
    let message = "qk_matmul_output_mode must be -1 (absent), 0, 1, 2, or 3.";
    refusal(&[("qk_matmul_output_mode", 7.0)], false, [false, false, true], message);
    let message = "scale must be greater than 0 if specified";
    refusal(&[("scale", -1.0)], false, [false; 3], message);
    refusal(&[("scale", 0.0)], false, [false; 3], message);
    let message = "past_key provided and present_key being null";
    refusal(&[], true, [false, true, false], message);
    let message = "past_value provided and present_value being null";
    refusal(&[], true, [true, false, false], message);
}

#[test]
fn valid_key_lengths_match_the_reference() {
    for rank4 in [true, false] {
        for causal in [false, true] {
            for q_len in [1, 3] {
                let mut c = Case::new(rank4, (3, 4, 2));
                c.q_len = q_len;
                c.kv_len = 6;
                c.causal = causal;
                c.nonpad = Some(vec![6, 4, 0]);
                check(&format!("nonpad causal={causal} q_len={q_len}"), &c, 51);
                c.present = false;
                c.softcap = 1.0;
                c.qk_mode = Some(2);
                c.float_mask = Some((vec![q_len, 6], uniform(52, q_len * 6, -1.0, 1.0)));
                check(&format!("nonpad softcap mask causal={causal} q_len={q_len}"), &c, 53);
            }
        }
    }
}
