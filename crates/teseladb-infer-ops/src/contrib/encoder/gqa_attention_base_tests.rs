//! The attention of GroupQueryAttention on the CPU (026 T262, T374): the refusals of its attributes, the scores the
//! node writes out after the softmax (plain and smooth) against the softmax of those it writes before it, and the
//! heads split over the threads in blocks that start inside a group of heads, which read their key-value head from a
//! buffer of their own, against one thread.

use teseladb_infer::exec::parallel::blocks;

use super::gqa_attention_base::probs_cost;
use super::group_query_attention_flash_tests::{Path, tester_for};
use crate::tests::support::{OpTester, uniform};

/// A first prompt of `b` batches of `s` positions, `n` heads over `kv_n` key-value heads of size `h`, with `attrs`,
/// asking for the scores when `scores` is set.
fn prompt(
    path: Path,
    (b, s, n, kv_n, h): (usize, usize, usize, usize, usize),
    attrs: &[(&str, i64)],
    scores: bool,
) -> OpTester {
    let mut t = tester_for(path);
    t.add_attribute_int("num_heads", n as i64);
    t.add_attribute_int("kv_num_heads", kv_n as i64);
    for (name, value) in attrs {
        t.add_attribute_int(name, *value);
    }
    t.add_input::<f32>(&[b, s, n * h], &uniform(3, b * s * n * h, -1.0, 1.0));
    t.add_input::<f32>(&[b, s, kv_n * h], &uniform(5, b * s * kv_n * h, -1.0, 1.0));
    t.add_input::<f32>(&[b, s, kv_n * h], &uniform(7, b * s * kv_n * h, -1.0, 1.0));
    t.add_optional_input_edge::<f32>();
    t.add_optional_input_edge::<f32>();
    let total = i32::try_from(s).unwrap();
    t.add_input::<i32>(&[b], &vec![total - 1; b]);
    t.add_input::<i32>(&[1], &[total]);
    for _ in 0..5 {
        t.add_optional_input_edge::<f32>();
    }
    for _ in 0..3 {
        t.add_output::<f32>(&[1], &[0.0]);
    }
    if scores {
        t.add_output::<f32>(&[1], &[0.0]);
    }
    t
}

#[test]
fn refuses_an_unknown_cache_quantization_and_head_counts_below_one() {
    let refusal = |attrs: &[(&str, i64)], quant: Option<&str>| {
        let mut t = tester_for(Path::Registered);
        for (name, value) in attrs {
            t.add_attribute_int(name, *value);
        }
        if let Some(name) = quant {
            t.add_attribute_string("k_quant_type", name);
        }
        t.create_kernel().unwrap_err()
    };
    let unknown = refusal(&[("num_heads", 2), ("kv_num_heads", 1)], Some("per_row"));
    assert!(
        unknown.contains(
            "Invalid KV quantization type: 'PER_ROW'. Valid values are: NONE, PER_TENSOR, PER_CHANNEL."
        ),
        "{unknown}"
    );
    // The names are read in any case.
    let mut lower = tester_for(Path::Registered);
    lower.add_attribute_int("num_heads", 2);
    lower.add_attribute_int("kv_num_heads", 1);
    lower.add_attribute_string("v_quant_type", "none");
    assert!(lower.create_kernel().is_ok());
    for (num_heads, kv_num_heads, name, value) in
        [(0, 1, "num_heads", 0), (2, -1, "kv_num_heads", -1), (-3, 1, "num_heads", -3)]
    {
        let refused = refusal(&[("num_heads", num_heads), ("kv_num_heads", kv_num_heads)], None);
        let want = format!("GroupQueryAttention: {name} must be positive, got {value}");
        assert!(refused.contains(&want), "{refused}");
    }
}

/// The softmax of the causal part of each row of scores `(B, N, S, S)` of a first prompt, the rest zeros; the smooth
/// one adds a score of zero to the maximum and the sum.
fn softmax_of_rows(scores: &[f32], s: usize, smooth: bool) -> Vec<f32> {
    let mut out = vec![0.0f32; scores.len()];
    for (r, (row, dest)) in scores.chunks(s).zip(out.chunks_mut(s)).enumerate() {
        let causal = &row[..r % s + 1];
        let max =
            causal.iter().copied().fold(if smooth { 0.0 } else { f32::NEG_INFINITY }, f32::max);
        let sum: f32 = causal.iter().map(|x| (x - max).exp()).sum::<f32>()
            + if smooth { (-max).exp() } else { 0.0 };
        for (d, x) in dest.iter_mut().zip(causal) {
            *d = (x - max).exp() / sum;
        }
    }
    out
}

#[test]
fn the_scores_after_the_softmax_are_the_softmax_of_those_before_it() {
    let dims = (2, 4, 4, 2, 8);
    for smooth in [0, 1] {
        let scores = |kind: i64| {
            let attrs = [("qk_output", kind), ("smooth_softmax", smooth)];
            let outputs = prompt(Path::Registered, dims, &attrs, true).outputs().unwrap();
            assert_eq!(outputs[3].shape().dims(), [2, 4, 4, 4]);
            outputs[3].as_slice::<f32>().unwrap().to_vec()
        };
        let (before, after) = (scores(1), scores(2));
        let want = softmax_of_rows(&before, 4, smooth == 1);
        for (i, (g, w)) in after.iter().zip(&want).enumerate() {
            assert!((g - w).abs() <= 1e-6, "smooth {smooth} element {i}: {g} vs {w}");
        }
    }
}

/// Whether the blocks of `heads` heads over `threads` threads have a block whose first heads belong to a key-value
/// head of an earlier block and are two or more, as the attention splits the heads with `factor` heads by key-value
/// head.
fn reuses_a_buffer_of_its_own(ranges: &[std::ops::Range<usize>], factor: usize) -> bool {
    ranges.iter().any(|range| {
        let owned_from = range.start.div_ceil(factor);
        range.clone().filter(|&i| i / factor < owned_from).count() >= 2
    })
}

#[test]
fn heads_in_blocks_that_start_inside_a_group_give_the_bits_of_one_thread() {
    let (b, n, kv_n) = (2, 6, 2);
    let factor = n / kv_n;
    let mut found = None;
    'search: for (s, h) in [(1, 8), (4, 16), (8, 32), (16, 64), (32, 64), (64, 128)] {
        for threads in 2..=16 {
            let ranges = blocks(b * n, &probs_cost(s, h, s), threads);
            if reuses_a_buffer_of_its_own(&ranges, factor) {
                found = Some((s, h, threads));
                break 'search;
            }
        }
    }
    let (s, h, threads) = found.expect("a split with a block starting inside a group");
    let run = |threads: usize| {
        let mut t = prompt(Path::Standard, (b, s, n, kv_n, h), &[], false);
        t.set_threads(threads);
        t.outputs()
            .unwrap()
            .iter()
            .map(|o| o.as_slice::<f32>().unwrap().to_vec())
            .collect::<Vec<_>>()
    };
    let (one, many) = (run(1), run(threads));
    for (i, (o, m)) in one.iter().zip(&many).enumerate() {
        let (o, m): (Vec<u32>, Vec<u32>) =
            (o.iter().map(|x| x.to_bits()).collect(), m.iter().map(|x| x.to_bits()).collect());
        assert_eq!(o, m, "output {i} with {threads} threads (s {s}, h {h})");
    }
}
