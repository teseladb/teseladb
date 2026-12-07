//! GroupQueryAttention with a windowed key-value cache (`sliding_window_cache=1`, 026 T262, T374), run step after
//! step with each step's present caches fed back as the next one's past, against a scalar attention over the
//! absolute sequence: each query reads the `local_window_size` keys up to its own position. The steps cross the
//! compaction of the cache in place and through a staging cache, on every path of the kernel. A prompt with an
//! attention bias (per head or broadcast) and sinks per head against the same reference with them. Also the
//! kernel's own refusals: the quantized cache, the scores with a window, the normalization weights and a missing
//! rotary cache.

use super::group_query_attention_flash_tests::{Path, tester_for};
use crate::tests::support::{OpTester, uniform};

const N: usize = 2;
const KV_N: usize = 1;
const H: usize = 8;
/// The capacity of the cache and the attention window.
const CAPACITY: usize = 6;
const WINDOW: usize = 4;

/// The absolute sequence of one batch: the query, key and value of each position.
struct Sequence {
    q: Vec<f32>,
    k: Vec<f32>,
    v: Vec<f32>,
}

impl Sequence {
    fn new(seed: u64, len: usize) -> Sequence {
        Sequence {
            q: uniform(seed, len * N * H, -1.0, 1.0),
            k: uniform(seed + 1, len * KV_N * H, -1.0, 1.0),
            v: uniform(seed + 2, len * KV_N * H, -1.0, 1.0),
        }
    }

    /// The attention output `(S, N · H)` of the queries at `[from, from + s)`, each over the window of keys that ends
    /// at its own position.
    fn reference(&self, from: usize, s: usize, window: usize) -> Vec<f32> {
        self.reference_with(from, s, window, &|_, _, _| 0.0, None)
    }

    /// [`Sequence::reference`] with `bias(head, i, j)` added to the score of query `i` of the step and key `j`, and
    /// with a sink per head: a score that enters the softmax's maximum and sum and reads no value.
    fn reference_with(
        &self,
        from: usize,
        s: usize,
        window: usize,
        bias: &dyn Fn(usize, usize, usize) -> f32,
        sink: Option<&[f32]>,
    ) -> Vec<f32> {
        let scale = 1.0 / (H as f32).sqrt();
        let mut out = vec![0.0f32; s * N * H];
        for i in 0..s {
            let pos = from + i;
            let first = (pos + 1).saturating_sub(window);
            for head in 0..N {
                let kv = head / (N / KV_N);
                let q = &self.q[(pos * N + head) * H..][..H];
                let key = |j: usize| &self.k[(j * KV_N + kv) * H..][..H];
                let scores: Vec<f32> = (first..=pos)
                    .map(|j| {
                        q.iter().zip(key(j)).map(|(a, b)| a * b).sum::<f32>() * scale
                            + bias(head, i, j)
                    })
                    .collect();
                let sink = sink.map(|sink| sink[head]);
                let max = scores.iter().copied().chain(sink).fold(f32::NEG_INFINITY, f32::max);
                let weights: Vec<f32> = scores.iter().map(|x| (x - max).exp()).collect();
                let sum = weights.iter().sum::<f32>() + sink.map_or(0.0, |x| (x - max).exp());
                let row = &mut out[(i * N + head) * H..][..H];
                for (w, j) in weights.iter().zip(first..=pos) {
                    let value = &self.v[(j * KV_N + kv) * H..][..H];
                    row.iter_mut().zip(value).for_each(|(o, x)| *o += w / sum * x);
                }
            }
        }
        out
    }
}

/// A windowed node of one batch: the new positions `[p, p + s)` over the past caches, which give the present ones.
fn windowed_tester(
    path: Path,
    seq: &Sequence,
    p: usize,
    s: usize,
    past: (&[f32], &[f32]),
) -> OpTester {
    let mut t = tester_for(path);
    t.add_attribute_int("num_heads", N as i64);
    t.add_attribute_int("kv_num_heads", KV_N as i64);
    t.add_attribute_int("local_window_size", WINDOW as i64);
    t.add_attribute_int("sliding_window_cache", 1);
    t.add_input::<f32>(&[1, s, N * H], &seq.q[p * N * H..(p + s) * N * H]);
    t.add_input::<f32>(&[1, s, KV_N * H], &seq.k[p * KV_N * H..(p + s) * KV_N * H]);
    t.add_input::<f32>(&[1, s, KV_N * H], &seq.v[p * KV_N * H..(p + s) * KV_N * H]);
    t.add_input::<f32>(&[1, KV_N, CAPACITY, H], past.0);
    t.add_input::<f32>(&[1, KV_N, CAPACITY, H], past.1);
    let total = i32::try_from(p + s).unwrap();
    t.add_input::<i32>(&[1], &[total - 1]);
    t.add_input::<i32>(&[1], &[total]);
    for _ in 0..5 {
        t.add_optional_input_edge::<f32>();
    }
    t
}

fn assert_close(got: &[f32], want: &[f32], label: &str) {
    assert_eq!(got.len(), want.len(), "{label}");
    for (i, (g, w)) in got.iter().zip(want).enumerate() {
        assert!((g - w).abs() <= 1e-5, "{label} element {i}: {g} vs {w}");
    }
}

/// The steps of a sequence: their new positions, a prompt first, then decodes and prompts over the past that cross
/// the compaction of the cache in place (a decode once the cache is full) and through a staging cache (a prompt
/// whose compaction would drop rows its first query reads).
const STEPS: [usize; 11] = [3, 1, 1, 1, 3, 1, 1, 2, 1, 4, 1];

#[test]
fn a_windowed_cache_attends_to_the_window_of_the_absolute_sequence() {
    let len: usize = STEPS.iter().sum();
    let seq = Sequence::new(17, len);
    for path in [Path::Standard, Path::Registered, Path::SmallBlocks, Path::SplitDecode] {
        let cache = KV_N * CAPACITY * H;
        let (mut past_k, mut past_v) = (vec![0.0f32; cache], vec![0.0f32; cache]);
        let mut p = 0;
        for s in STEPS {
            let mut t = windowed_tester(path, &seq, p, s, (&past_k, &past_v));
            t.add_output::<f32>(&[1], &[0.0]);
            t.add_output::<f32>(&[1], &[0.0]);
            t.add_output::<f32>(&[1], &[0.0]);
            let outputs = t.outputs().unwrap_or_else(|e| panic!("{path:?} step at {p}: {e}"));
            let label = format!("{path:?} step of {s} at {p}");
            assert_close(
                outputs[0].as_slice::<f32>().unwrap(),
                &seq.reference(p, s, WINDOW),
                &label,
            );
            assert_eq!(outputs[1].shape().dims(), [1, KV_N, CAPACITY, H], "{label}");
            past_k = outputs[1].as_slice::<f32>().unwrap().to_vec();
            past_v = outputs[2].as_slice::<f32>().unwrap().to_vec();
            p += s;
        }
    }
}

/// A first prompt of `S` positions, with an attention bias of `(1, heads, S, S)` and a sink per head when given, on
/// each path of the kernel, against the scalar attention with them.
#[test]
fn a_prompt_adds_its_attention_bias_and_its_sinks_as_the_reference() {
    const S: usize = 3;
    let seq = Sequence::new(53, S);
    let sink = [0.75f32, -0.5];
    for path in [Path::Standard, Path::Registered, Path::SmallBlocks, Path::SplitDecode] {
        for (heads, with_sink) in [(N, false), (1, false), (N, true), (0, true)] {
            let bias = uniform(59, heads * S * S, -1.0, 1.0);
            let mut t = tester_for(path);
            t.add_attribute_int("num_heads", N as i64);
            t.add_attribute_int("kv_num_heads", KV_N as i64);
            t.add_input::<f32>(&[1, S, N * H], &seq.q);
            t.add_input::<f32>(&[1, S, KV_N * H], &seq.k);
            t.add_input::<f32>(&[1, S, KV_N * H], &seq.v);
            t.add_input::<f32>(&[1, KV_N, 0, H], &[]);
            t.add_input::<f32>(&[1, KV_N, 0, H], &[]);
            t.add_input::<i32>(&[1], &[S as i32 - 1]);
            t.add_input::<i32>(&[1], &[S as i32]);
            for _ in 0..3 {
                t.add_optional_input_edge::<f32>();
            }
            if heads == 0 {
                t.add_optional_input_edge::<f32>();
            } else {
                t.add_input::<f32>(&[1, heads, S, S], &bias);
            }
            if with_sink {
                t.add_input::<f32>(&[N], &sink);
            } else {
                t.add_optional_input_edge::<f32>();
            }
            for _ in 0..3 {
                t.add_output::<f32>(&[1], &[0.0]);
            }
            let label = format!("{path:?} bias over {heads} heads, sink {with_sink}");
            let outputs = t.outputs().unwrap_or_else(|e| panic!("{label}: {e}"));
            let read = |head: usize, i: usize, j: usize| {
                if heads == 0 { 0.0 } else { bias[((head % heads) * S + i) * S + j] }
            };
            let want = seq.reference_with(0, S, usize::MAX, &read, with_sink.then_some(&sink[..]));
            assert_close(outputs[0].as_slice::<f32>().unwrap(), &want, &label);
        }
    }
}

/// A decode of one position over a dynamic cache of the `p` positions before it, `seqlens_k` given.
fn dynamic_decode(seq: &Sequence, p: usize, seqlens_k: i32) -> OpTester {
    let mut t = tester_for(Path::Registered);
    t.add_attribute_int("num_heads", N as i64);
    t.add_attribute_int("kv_num_heads", KV_N as i64);
    t.add_input::<f32>(&[1, 1, N * H], &seq.q[p * N * H..(p + 1) * N * H]);
    t.add_input::<f32>(&[1, 1, KV_N * H], &seq.k[p * KV_N * H..(p + 1) * KV_N * H]);
    t.add_input::<f32>(&[1, 1, KV_N * H], &seq.v[p * KV_N * H..(p + 1) * KV_N * H]);
    // With one key head, the past `(1, 1, P, H)` is the sequence's first `P` rows.
    t.add_input::<f32>(&[1, KV_N, p, H], &seq.k[..p * KV_N * H]);
    t.add_input::<f32>(&[1, KV_N, p, H], &seq.v[..p * KV_N * H]);
    t.add_input::<i32>(&[1], &[seqlens_k]);
    t.add_input::<i32>(&[1], &[i32::try_from(p + 1).unwrap()]);
    for _ in 0..5 {
        t.add_optional_input_edge::<f32>();
    }
    for _ in 0..3 {
        t.add_output::<f32>(&[1], &[0.0]);
    }
    t
}

#[test]
fn a_decode_reads_every_past_row_of_a_dynamic_cache() {
    // seqlens_k at the last row of the present copies the whole past; one more is refused before any copy.
    let seq = Sequence::new(41, 4);
    let outputs = dynamic_decode(&seq, 3, 3).outputs().unwrap();
    assert_close(outputs[0].as_slice::<f32>().unwrap(), &seq.reference(3, 1, 4), "decode");
    assert_eq!(&outputs[1].as_slice::<f32>().unwrap()[..3 * H], &seq.k[..3 * H]);
    dynamic_decode(&seq, 3, 4).run_expect_failure("seqlens_k[0] = 4 is out of range [0, 4)");
}

#[test]
fn a_windowed_step_without_present_outputs_gives_the_same_output() {
    // The cache filled by a first prompt of 5, then a decode whose present caches the node leaves out.
    let seq = Sequence::new(29, 6);
    let cache = KV_N * CAPACITY * H;
    let mut t =
        windowed_tester(Path::Registered, &seq, 0, 5, (&vec![0.0; cache], &vec![0.0; cache]));
    for _ in 0..3 {
        t.add_output::<f32>(&[1], &[0.0]);
    }
    let first = t.outputs().unwrap();
    let (past_k, past_v) =
        (first[1].as_slice::<f32>().unwrap(), first[2].as_slice::<f32>().unwrap());
    for keep_key in [false, true] {
        let mut t = windowed_tester(Path::Registered, &seq, 5, 1, (past_k, past_v));
        t.add_output::<f32>(&[1], &[0.0]);
        if keep_key {
            t.add_output::<f32>(&[1], &[0.0]);
        } else {
            t.add_optional_output_edge::<f32>();
        }
        t.add_optional_output_edge::<f32>();
        let outputs = t.outputs().unwrap();
        assert_eq!(outputs.len(), 1 + usize::from(keep_key));
        assert_close(outputs[0].as_slice::<f32>().unwrap(), &seq.reference(5, 1, WINDOW), "decode");
    }
}

#[test]
fn a_windowed_cache_refuses_a_seqlens_k_shorter_than_the_step() {
    let seq = Sequence::new(3, 2);
    let cache = KV_N * CAPACITY * H;
    let mut t = tester_for(Path::Registered);
    t.add_attribute_int("num_heads", N as i64);
    t.add_attribute_int("kv_num_heads", KV_N as i64);
    t.add_attribute_int("local_window_size", WINDOW as i64);
    t.add_attribute_int("sliding_window_cache", 1);
    t.add_input::<f32>(&[1, 2, N * H], &seq.q);
    t.add_input::<f32>(&[1, 2, KV_N * H], &seq.k);
    t.add_input::<f32>(&[1, 2, KV_N * H], &seq.v);
    t.add_input::<f32>(&[1, KV_N, CAPACITY, H], &vec![0.0; cache]);
    t.add_input::<f32>(&[1, KV_N, CAPACITY, H], &vec![0.0; cache]);
    t.add_input::<i32>(&[1], &[0]);
    t.add_input::<i32>(&[1], &[3]);
    for _ in 0..5 {
        t.add_optional_input_edge::<f32>();
    }
    for _ in 0..3 {
        t.add_output::<f32>(&[1], &[0.0]);
    }
    t.run_expect_failure("seqlens_k[0] = 0 is too small for sequence_length 2");
}

#[test]
fn a_windowed_cache_refuses_the_scores_and_a_window_of_zero() {
    let seq = Sequence::new(5, 1);
    let cache = KV_N * CAPACITY * H;
    let mut t =
        windowed_tester(Path::Registered, &seq, 0, 1, (&vec![0.0; cache], &vec![0.0; cache]));
    t.add_attribute_int("qk_output", 1);
    for _ in 0..4 {
        t.add_output::<f32>(&[1], &[0.0]);
    }
    t.run_expect_failure(
        "GroupQueryAttention (CPU): qk_output is not implemented with sliding_window_cache=1.",
    );

    for window in [None, Some(0)] {
        let mut t = tester_for(Path::Registered);
        t.add_attribute_int("num_heads", N as i64);
        t.add_attribute_int("kv_num_heads", KV_N as i64);
        t.add_attribute_int("sliding_window_cache", 1);
        if let Some(w) = window {
            t.add_attribute_int("local_window_size", w);
        }
        t.add_input::<f32>(&[1, 1, N * H], &seq.q);
        let refusal = t.create_kernel().unwrap_err();
        assert!(
            refusal.contains(
                "GroupQueryAttention (CPU): sliding_window_cache=1 requires local_window_size > 0."
            ),
            "{refusal}"
        );
    }
}

/// A scale of the cache: absent, or whether it is float and its length.
type Scale = Option<(bool, usize)>;
/// The string attributes of a node.
type Attrs<'a> = &'a [(&'a str, &'a str)];

/// A first prompt of 2 positions over a past of 2 rows of i8, as a quantized cache gives it, with `attrs` and the
/// scales of `scales` (none, or the element type and length of each).
fn quantized(attrs: Attrs<'_>, bit_width: i64, scales: [Scale; 2]) -> OpTester {
    let mut t = tester_for(Path::Registered);
    t.add_attribute_int("num_heads", N as i64);
    t.add_attribute_int("kv_num_heads", KV_N as i64);
    t.add_attribute_int("kv_cache_bit_width", bit_width);
    for (name, value) in attrs {
        t.add_attribute_string(name, value);
    }
    t.add_input::<f32>(&[1, 2, N * H], &[0.1; 2 * N * H]);
    t.add_input::<f32>(&[1, 2, KV_N * H], &[0.1; 2 * KV_N * H]);
    t.add_input::<f32>(&[1, 2, KV_N * H], &[0.1; 2 * KV_N * H]);
    let packed = if bit_width == 4 { H / 2 } else { H };
    t.add_input::<i8>(&[1, KV_N, 2, packed], &vec![0; 2 * KV_N * packed]);
    t.add_input::<i8>(&[1, KV_N, 2, packed], &vec![0; 2 * KV_N * packed]);
    t.add_input::<i32>(&[1], &[1]);
    t.add_input::<i32>(&[1], &[2]);
    for _ in 0..5 {
        t.add_optional_input_edge::<f32>();
    }
    for scale in scales {
        match scale {
            None => {
                t.add_optional_input_edge::<f32>();
            }
            Some((true, len)) => {
                t.add_input::<f32>(&[len], &vec![1.0; len]);
            }
            Some((false, len)) => {
                t.add_input::<i32>(&[len], &vec![1; len]);
            }
        }
    }
    t.add_output::<f32>(&[1], &[0.0]);
    t
}

#[test]
fn checks_the_quantization_of_the_cache() {
    let per_tensor = [("k_quant_type", "PER_TENSOR"), ("v_quant_type", "PER_TENSOR")];
    let per_channel = [("k_quant_type", "PER_CHANNEL"), ("v_quant_type", "PER_CHANNEL")];
    let f = |len| Some((true, len));
    let cases: [(Attrs<'_>, i64, [Scale; 2], &str); 9] = [
        (&[], 8, [None, None], "kv_cache_bit_width must be 0 when quantization is disabled, got 8"),
        (
            &[("k_quant_type", "PER_TENSOR"), ("v_quant_type", "PER_CHANNEL")],
            8,
            [f(1), f(1)],
            "CPU GroupQueryAttention requires k_quant_type == v_quant_type, got different types",
        ),
        (
            &per_tensor,
            2,
            [f(1), f(1)],
            "kv_cache_bit_width must be 4 or 8 when quantization is enabled, got 2",
        ),
        (&per_tensor, 8, [f(1), None], "v_scale must be provided when v_quant_type is not NONE"),
        (&per_tensor, 8, [Some((false, 1)), f(1)], "k_scale must be float tensor"),
        (&per_tensor, 8, [f(1), Some((false, 1))], "v_scale must be float tensor"),
        (
            &per_channel,
            8,
            [f(1), f(KV_N * H)],
            "k_scale shape mismatch: expected 8 elements, got 1",
        ),
        (
            &per_channel,
            4,
            [f(KV_N * H), f(2)],
            "v_scale shape mismatch: expected 8 elements, got 2",
        ),
        (
            &per_tensor,
            8,
            [f(1), f(1)],
            "GroupQueryAttention (CPU): a quantized KV cache needs the quantized KV kernels, which this build \
             leaves out",
        ),
    ];
    for (attrs, bit_width, scales, message) in cases {
        quantized(attrs, bit_width, scales).run_expect_failure(message);
    }
}

/// A first prompt of 2 positions without a past, plus `extra` inputs after the node's eleven.
fn prompt(extra: &[Option<usize>], attrs: &[(&str, i64)]) -> OpTester {
    let mut t = tester_for(Path::Registered);
    t.add_attribute_int("num_heads", N as i64);
    t.add_attribute_int("kv_num_heads", KV_N as i64);
    for (name, value) in attrs {
        t.add_attribute_int(name, *value);
    }
    t.add_input::<f32>(&[1, 2, N * H], &[0.1; 2 * N * H]);
    t.add_input::<f32>(&[1, 2, KV_N * H], &[0.1; 2 * KV_N * H]);
    t.add_input::<f32>(&[1, 2, KV_N * H], &[0.1; 2 * KV_N * H]);
    t.add_optional_input_edge::<f32>();
    t.add_optional_input_edge::<f32>();
    t.add_input::<i32>(&[1], &[1]);
    t.add_input::<i32>(&[1], &[2]);
    for _ in 0..5 {
        t.add_optional_input_edge::<f32>();
    }
    for input in extra {
        match input {
            Some(len) => {
                t.add_input::<f32>(&[*len], &vec![1.0; *len]);
            }
            None => {
                t.add_optional_input_edge::<f32>();
            }
        }
    }
    t.add_output::<f32>(&[1], &[0.0]);
    t
}

#[test]
fn refuses_the_key_normalization_weight_alone_and_rotary_without_caches() {
    prompt(&[None, None, None, Some(H)], &[]).run_expect_failure(
        "GroupQueryAttention (CPU): q_norm_weight / k_norm_weight inputs are not supported.",
    );
    prompt(&[], &[("do_rotary", 1)])
        .run_expect_failure("cos_cache and sin_cache must be provided when do_rotary is true");
}
