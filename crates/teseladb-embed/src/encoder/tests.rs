//! The native steps of `contracts/encoder.md` (026 T307, FR-080, FR-125): the prefixes, the cut to `maxTokens`, the
//! batches sorted by length and padded to a multiple of 16 within their two caps, the token tensors in `i64` and `i32`
//! with and without token types, the pooling by masked mean, by the first token and by the last one that is not
//! padding, the Matryoshka cut and the normalization in their order, and the sparse output. The references are plain
//! computations in `f64` over the same values.

use teseladb_infer::tensor::{DataType, JobMemory, Tensor};

use super::batch::{Batch, padded_tokens, plan_batches};
use super::input::{
    GraphInput, Prefixes, Role, TextTokenizer, TokenInput, WithSpecialTokens, batch_tensors,
    encode_text,
};
use super::output::{finish_dense, sparse_terms};
use super::pooling::{TokenVectors, pool};
use super::{MAX_BATCH_TEXTS, MAX_BATCH_TOKENS, PAD_MULTIPLE};
use crate::import::SparseActivation;
use crate::tokenizer::stream::Scratch;
use crate::weights::descriptor::Pooling;

/// Start and end tokens of the test tokenizer's template.
const CLS: u32 = 101;
const SEP: u32 = 102;
/// The padding token of the tests.
const PAD: u32 = 0;
/// Largest relative error of the native steps in `f32` against their reference in `f64`.
const TOLERANCE: f64 = 1e-5;

/// A tokenizer of the tests: one token per byte, `4 + byte`, and no special tokens of its own.
pub(crate) struct ByteTokenizer;

impl TextTokenizer for ByteTokenizer {
    fn encode(
        &self,
        text: &str,
        max_tokens: usize,
        _scratch: &mut Scratch,
        out: &mut Vec<u32>,
    ) -> bool {
        out.extend(text.bytes().take(max_tokens).map(|b| 4 + u32::from(b)));
        text.len() > max_tokens
    }

    fn special_tokens(&self) -> (&[u32], &[u32]) {
        (&[], &[])
    }
}

fn bert() -> WithSpecialTokens<ByteTokenizer> {
    WithSpecialTokens { tokenizer: ByteTokenizer, before: vec![CLS], after: vec![SEP] }
}

fn ids_of(text: &str) -> Vec<u32> {
    text.bytes().map(|b| 4 + u32::from(b)).collect()
}

/// Values in [-2, 2) from a fixed seed, the same on every run.
fn values(seed: u64, n: usize) -> Vec<f32> {
    let mut state = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
    (0..n)
        .map(|_| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            ((state >> 40) as f64 / f64::from(1u32 << 24) * 4.0 - 2.0) as f32
        })
        .collect()
}

fn assert_close(actual: &[f32], expected: &[f64]) {
    assert_eq!(actual.len(), expected.len(), "{actual:?} against {expected:?}");
    for (i, (a, e)) in actual.iter().zip(expected).enumerate() {
        let error = (f64::from(*a) - e).abs() / e.abs().max(1.0);
        assert!(error <= TOLERANCE, "element {i}: {a} against {e}");
    }
}

#[test]
fn the_prefix_of_the_role_goes_before_the_text_and_is_tokenized_with_it() {
    let prefixes = Prefixes { query: "query: ", document: "passage: " };
    let mut out = Vec::new();
    let cut =
        encode_text(&bert(), prefixes.of(Role::Query), "fox", 64, &mut Scratch::new(), &mut out);
    assert!(!cut);
    let mut expected = vec![CLS];
    expected.extend(ids_of("query: fox"));
    expected.push(SEP);
    assert_eq!(out, expected);
    encode_text(&bert(), prefixes.of(Role::Document), "fox", 64, &mut Scratch::new(), &mut out);
    assert_eq!(&out[1..10], &ids_of("passage: ")[..]);
    // A model without prefixes tokenizes the text alone.
    let none = Prefixes { query: "", document: "" };
    encode_text(&bert(), none.of(Role::Query), "fox", 64, &mut Scratch::new(), &mut out);
    assert_eq!(out, [vec![CLS], ids_of("fox"), vec![SEP]].concat());
}

#[test]
fn the_cut_to_max_tokens_keeps_the_special_tokens_at_both_ends() {
    let mut out = Vec::new();
    let text = "abcdefghij";
    // Room for 4 tokens of the text between the two special tokens.
    let cut = encode_text(&bert(), "", text, 6, &mut Scratch::new(), &mut out);
    assert!(cut);
    assert_eq!(out, [vec![CLS], ids_of("abcd"), vec![SEP]].concat());
    // A text that fits whole is not cut, the special tokens counted.
    let cut = encode_text(&bert(), "", text, 12, &mut Scratch::new(), &mut out);
    assert!(!cut);
    assert_eq!(out.len(), 12);
    // The prefix counts within the cut.
    let cut = encode_text(&bert(), "ab", "cdef", 4, &mut Scratch::new(), &mut out);
    assert!(cut);
    assert_eq!(out, [vec![CLS], ids_of("ab"), vec![SEP]].concat());
    // Without special tokens the whole room is the text's.
    let cut = encode_text(&ByteTokenizer, "", text, 3, &mut Scratch::new(), &mut out);
    assert!(cut);
    assert_eq!(out, ids_of("abc"));
    // Special tokens over the maximum: the maximum still holds.
    let wide =
        WithSpecialTokens { tokenizer: ByteTokenizer, before: vec![1, 2, 3], after: vec![4, 5] };
    let cut = encode_text(&wide, "", text, 4, &mut Scratch::new(), &mut out);
    assert!(cut);
    assert_eq!(out, [1, 2, 3, 4]);
}

#[test]
fn a_batch_pads_to_the_next_multiple_of_16() {
    assert_eq!(PAD_MULTIPLE, 16);
    for (longest, padded) in
        [(1, 16), (15, 16), (16, 16), (17, 32), (100, 112), (512, 512), (8192, 8192)]
    {
        assert_eq!(padded_tokens(longest), padded, "longest {longest}");
    }
}

/// Every text is in exactly one batch, the batches go by length from the longest, each within both caps and padded
/// to its longest text.
fn check_plan(lengths: &[usize], plan: &[Batch]) {
    let mut seen = vec![0u32; lengths.len()];
    let mut previous = usize::MAX;
    for b in plan {
        assert!(!b.texts.is_empty());
        assert!(b.texts.len() <= MAX_BATCH_TEXTS);
        let longest = b.texts.iter().map(|&t| lengths[t]).max().unwrap_or(0);
        assert_eq!(b.tokens, padded_tokens(longest));
        assert!(b.texts.len() == 1 || b.texts.len() * b.tokens <= MAX_BATCH_TOKENS);
        for &t in &b.texts {
            assert!(lengths[t] <= previous, "the texts go from the longest");
            previous = lengths[t];
            seen[t] += 1;
        }
    }
    assert!(seen.iter().all(|&n| n == 1), "{seen:?}");
}

#[test]
fn the_texts_of_a_job_are_sorted_by_tokens_and_split_within_the_two_caps() {
    // Mixed lengths: sorted from the longest, so similar lengths share a batch.
    let lengths = [3, 40, 7, 40, 18, 1, 33];
    let plan = plan_batches(&lengths);
    check_plan(&lengths, &plan);
    assert_eq!(plan.len(), 1);
    assert_eq!(plan[0].texts, [1, 3, 6, 4, 2, 0, 5]);
    assert_eq!(plan[0].tokens, 48);

    // 300 short texts: the cap of 256 texts.
    let lengths = vec![5; 300];
    let plan = plan_batches(&lengths);
    check_plan(&lengths, &plan);
    assert_eq!(plan.iter().map(|b| b.texts.len()).collect::<Vec<_>>(), [256, 44]);

    // Long texts: the cap of 16,384 tokens with the padding.
    let lengths = [8000, 8000, 8000, 300, 300];
    let plan = plan_batches(&lengths);
    check_plan(&lengths, &plan);
    assert_eq!(plan[0].texts, [0, 1]);
    assert_eq!(plan[0].tokens, 8000);
    // The batch is padded to its longest text: a third text of 8,000 tokens does not fit, a short one does.
    assert_eq!(plan[1].texts, [2, 3]);
    assert_eq!(plan[1].tokens, 8000);
    assert_eq!(plan[2].texts, [4]);
    assert_eq!(plan[2].tokens, 304);
    // A text of the longest a model takes goes alone.
    let lengths = [8192, 8192, 10];
    let plan = plan_batches(&lengths);
    check_plan(&lengths, &plan);
    assert_eq!(plan.len(), 2);
    assert_eq!(plan[0].texts, [0, 1]);
    assert_eq!(plan_batches(&[]), Vec::<Batch>::new());
}

fn read<T: Copy + teseladb_infer::tensor::Element>(t: &Tensor<'_>) -> Vec<T> {
    t.to_vec::<T>().unwrap()
}

#[test]
fn the_token_tensors_take_the_types_and_the_inputs_of_the_graph() {
    let a = [CLS, 7, 8, SEP];
    let b = [CLS, 9, SEP];
    let texts: [&[u32]; 2] = [&a, &b];
    for dtype in [DataType::I64, DataType::I32] {
        for with_types in [false, true] {
            let mut inputs = vec![
                GraphInput { role: TokenInput::Ids, dtype },
                GraphInput { role: TokenInput::Mask, dtype },
            ];
            if with_types {
                inputs.push(GraphInput { role: TokenInput::TokenTypes, dtype });
            }
            let mut memory = JobMemory::new(1 << 20);
            let tensors = batch_tensors(&inputs, &texts, 16, PAD, &mut memory).unwrap();
            assert_eq!(tensors.len(), inputs.len());
            let width = dtype.size();
            assert_eq!(memory.used(), inputs.len() * 2 * 16 * width, "taken from the job");
            let mut ids = vec![i64::from(PAD); 32];
            let mut mask = vec![0i64; 32];
            for (row, text) in texts.iter().enumerate() {
                for (i, &id) in text.iter().enumerate() {
                    ids[row * 16 + i] = i64::from(id);
                    mask[row * 16 + i] = 1;
                }
            }
            let expected = [ids, mask, vec![0i64; 32]];
            for (t, want) in tensors.iter().zip(&expected) {
                assert_eq!(t.dtype(), dtype);
                assert_eq!(t.shape().dims(), [2, 16]);
                let got: Vec<i64> = match dtype {
                    DataType::I32 => read::<i32>(t).into_iter().map(i64::from).collect(),
                    _ => read::<i64>(t),
                };
                assert_eq!(&got, want);
            }
            for t in tensors {
                t.release(&mut memory);
            }
            assert_eq!(memory.used(), 0);
        }
    }
}

#[test]
fn token_tensors_that_do_not_fit_in_the_memory_of_the_job_reserve_nothing() {
    let a = [CLS, 7, SEP];
    let texts: [&[u32]; 1] = [&a];
    let inputs = [
        GraphInput { role: TokenInput::Ids, dtype: DataType::I64 },
        GraphInput { role: TokenInput::Mask, dtype: DataType::I64 },
    ];
    // Room for the first tensor only.
    let mut memory = JobMemory::new(16 * 8 + 8);
    assert!(batch_tensors(&inputs, &texts, 16, PAD, &mut memory).is_err());
    assert_eq!(memory.used(), 0);
    // A type that is not a token type.
    let float = [GraphInput { role: TokenInput::Ids, dtype: DataType::F32 }];
    let mut memory = JobMemory::new(1 << 20);
    assert!(batch_tensors(&float, &texts, 16, PAD, &mut memory).is_err());
    assert_eq!(memory.used(), 0);
}

/// The reference pooling in `f64` of row `row` with `length` tokens that are not padding.
fn reference_pool(
    pooling: Pooling,
    h: &[f32],
    tokens: usize,
    width: usize,
    row: usize,
    length: usize,
) -> Vec<f64> {
    let at = |t: usize, d: usize| f64::from(h[(row * tokens + t) * width + d]);
    (0..width)
        .map(|d| match pooling {
            Pooling::Mean => (0..length).map(|t| at(t, d)).sum::<f64>() / length as f64,
            Pooling::First => at(0, d),
            Pooling::Last => at(length - 1, d),
            Pooling::None => f64::from(h[row * width + d]),
        })
        .collect()
}

#[test]
fn pooling_by_masked_mean_first_and_last_token_matches_the_reference() {
    let (batch, tokens, width) = (3, 32, 24);
    let mut hidden = values(7, batch * tokens * width);
    let lengths = [32, 5, 1];
    // The padding holds values far from the rest: none of them may reach a pooled vector.
    for (row, &length) in lengths.iter().enumerate() {
        for t in length..tokens {
            for d in 0..width {
                hidden[(row * tokens + t) * width + d] = 1.0e6;
            }
        }
    }
    let view = TokenVectors { values: &hidden, tokens, width };
    for pooling in [Pooling::Mean, Pooling::First, Pooling::Last] {
        for (row, &length) in lengths.iter().enumerate() {
            let mut out = Vec::new();
            pool(pooling, &view, row, length, &mut out);
            assert_close(&out, &reference_pool(pooling, &hidden, tokens, width, row, length));
        }
    }
    // Without pooling the graph gives one vector per text: (batch, width).
    let sentence = values(9, batch * width);
    let view = TokenVectors { values: &sentence, tokens: 1, width };
    let mut out = Vec::new();
    pool(Pooling::None, &view, 2, 4, &mut out);
    assert_close(&out, &reference_pool(Pooling::None, &sentence, 1, width, 2, 4));
}

fn reference_finish(v: &[f32], dimensions: usize, normalize: bool) -> Vec<f64> {
    let cut: Vec<f64> = v[..dimensions].iter().map(|&x| f64::from(x)).collect();
    if !normalize {
        return cut;
    }
    let norm = cut.iter().map(|x| x * x).sum::<f64>().sqrt().max(1e-12);
    cut.iter().map(|x| x / norm).collect()
}

#[test]
fn the_matryoshka_cut_goes_before_the_normalization() {
    let v = values(11, 64);
    for (dimensions, normalize) in [(64, false), (64, true), (16, false), (16, true), (8, true)] {
        let mut out = v.clone();
        finish_dense(&mut out, dimensions, normalize);
        assert_close(&out, &reference_finish(&v, dimensions, normalize));
        if normalize {
            let norm: f64 = out.iter().map(|&x| f64::from(x) * f64::from(x)).sum();
            assert!((norm - 1.0).abs() < 1e-5, "the cut vector has norm 1: {norm}");
        }
    }
    // Normalizing before the cut gives another vector: the order is the reference's.
    let mut whole = v.clone();
    finish_dense(&mut whole, 64, true);
    let mut cut = v.clone();
    finish_dense(&mut cut, 16, true);
    assert!(whole[..16].iter().zip(&cut).any(|(a, b)| (a - b).abs() > 1e-3));
    // A vector of zeros stays zeros, as the reference divides by the norm with its floor.
    let mut zeros = vec![0.0f32; 8];
    finish_dense(&mut zeros, 8, true);
    assert_eq!(zeros, [0.0; 8]);
}

fn reference_sparse(
    logits: &[f32],
    tokens: usize,
    vocabulary: usize,
    row: usize,
    length: usize,
    twice: bool,
) -> Vec<(u32, f64)> {
    (0..vocabulary)
        .filter_map(|v| {
            let weight = (0..length)
                .map(|t| {
                    let once = (1.0
                        + f64::from(logits[(row * tokens + t) * vocabulary + v]).max(0.0))
                    .ln();
                    if twice { (1.0 + once).ln() } else { once }
                })
                .fold(0.0f64, f64::max);
            (weight > 0.0).then_some((v as u32, weight))
        })
        .collect()
}

#[test]
fn the_sparse_output_is_the_masked_maximum_of_the_activation_per_term() {
    let (batch, tokens, vocabulary) = (2, 16, 50);
    let mut logits = values(13, batch * tokens * vocabulary);
    let lengths = [16, 3];
    for t in lengths[1]..tokens {
        for v in 0..vocabulary {
            logits[(tokens + t) * vocabulary + v] = 40.0;
        }
    }
    let view = TokenVectors { values: &logits, tokens, width: vocabulary };
    for ((row, &length), activation) in
        lengths.iter().enumerate().flat_map(|r| SparseActivation::ALL.map(|a| (r, a)))
    {
        let mut out = Vec::new();
        sparse_terms(&view, row, length, activation, &mut out);
        let twice = activation == SparseActivation::Log1pRelu;
        let expected = reference_sparse(&logits, tokens, vocabulary, row, length, twice);
        assert_eq!(
            out.iter().map(|t| t.0).collect::<Vec<_>>(),
            expected.iter().map(|t| t.0).collect::<Vec<_>>()
        );
        let got: Vec<f32> = out.iter().map(|t| t.1).collect();
        let want: Vec<f64> = expected.iter().map(|t| t.1).collect();
        assert_close(&got, &want);
        assert!(out.iter().all(|t| t.1 > 0.0), "terms of weight 0 are left out");
    }
    // Logits all at or under zero give no term.
    let quiet = vec![-1.0f32; tokens * vocabulary];
    let view = TokenVectors { values: &quiet, tokens, width: vocabulary };
    let mut out = vec![(1, 1.0)];
    sparse_terms(&view, 0, tokens, SparseActivation::Relu, &mut out);
    assert!(out.is_empty());
}
