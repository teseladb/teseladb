//! Tests of the static model's maths in the order of `contracts/static-model.md` (026 T071, FR-025, FR-026).
//!
//! Besides the cases computed by hand, `tests/data/static/encode_cases.safetensors` holds the vectors that the
//! reference tool's `encode` (compatibility repository, `embed/tools/quantize_static.py`) gives for a fixed int8 table
//! and several token lists, normalized and not, with and without token weights. The node's vectors have to be the same
//! bits (research.md R4: no tolerance for level 1).

use super::finish::{normalized, unnormalized};
use super::kernels::RowSums;
use super::pool::Pool;
use super::{MAX_TOKENS, StaticModelError, StaticTableView, embed};
use crate::weights::safetensors::SafeTensors;

const ENCODE_CASES: &[u8] = include_bytes!("../../tests/data/static/encode_cases.safetensors");
const ENCODE_CASES_SHA256: &str =
    "e9497fc6015181c8a65a5c7b2684becf1200ea6094f8a3cfa7d374a02c7fd0e5";
/// Token lists of the data file: `tokens_0` to `tokens_6`.
const ENCODE_LISTS: usize = 7;
/// Lists compared: all natively; under Miri, which looks for undefined behaviour and takes milliseconds per token, the
/// first three, the shortest. The two of 16 384 tokens run natively.
const ENCODE_LISTS_RUN: usize = if cfg!(miri) { 3 } else { ENCODE_LISTS };
/// Tokens of the longest text: the limit natively, and under Miri, where each token takes milliseconds, a sixteenth
/// of it.
const MOST_TOKENS_RUN: usize = if cfg!(miri) { MAX_TOKENS / 16 } else { MAX_TOKENS };

const ROWS: [i8; 6] = [3, -4, 1, 0, 0, 0];
const ONES: [u8; 3] = [1, 1, 1];

fn view<'a>(rows: &'a [i8], weights: &'a [u8], normalize: bool, scale: f32) -> StaticTableView<'a> {
    StaticTableView::new(rows, weights, rows.len() / weights.len(), scale, normalize).unwrap()
}

fn bits(v: &[f32]) -> Vec<u32> {
    v.iter().map(|x| x.to_bits()).collect()
}

#[test]
fn one_token_is_its_row_divided_by_its_norm() {
    // acc = (3, -4), s = 25, norm = 5.
    let out = embed(&view(&ROWS, &ONES, true, 1.0), &[0], RowSums::scalar()).unwrap().unwrap();
    assert_eq!(bits(&out), bits(&[(3.0f64 / 5.0) as f32, (-4.0f64 / 5.0) as f32]));
}

#[test]
fn repeated_tokens_add_up_before_the_norm_and_a_weight_counts_as_repetitions() {
    let table = view(&ROWS, &ONES, true, 1.0);
    // acc = (7, -8) for 0, 0, 1.
    let out = embed(&table, &[0, 0, 1], RowSums::scalar()).unwrap().unwrap();
    let norm = 113f64.sqrt();
    assert_eq!(bits(&out), bits(&[(7.0 / norm) as f32, (-8.0 / norm) as f32]));
    let weights = [2, 1, 1];
    let weighted =
        embed(&view(&ROWS, &weights, true, 1.0), &[0, 1], RowSums::scalar()).unwrap().unwrap();
    assert_eq!(bits(&weighted), bits(&out));
}

#[test]
fn the_most_tokens_do_not_overflow_the_accumulator() {
    let rows = [127i8, -127];
    let weights = [u8::MAX];
    let tokens = vec![0u32; MOST_TOKENS_RUN];
    let mut pool = Pool::new(2);
    pool.add_tokens(&view(&rows, &weights, false, 1.0), &tokens, RowSums::scalar()).unwrap();
    let most = 127 * 255 * MOST_TOKENS_RUN as i32;
    assert_eq!(pool.accumulators(), [most, -most]);
    // Without normalizing, the sum over the weights and the scale is the row again.
    let out =
        embed(&view(&rows, &weights, false, 1.0), &tokens, RowSums::scalar()).unwrap().unwrap();
    assert_eq!(out, [127.0, -127.0]);
}

#[test]
fn one_token_over_the_limit_is_refused() {
    let tokens = vec![0u32; MAX_TOKENS + 1];
    assert_eq!(
        embed(&view(&ROWS, &ONES, true, 1.0), &tokens, RowSums::scalar()),
        Err(StaticModelError::TooManyTokens { limit: MAX_TOKENS })
    );
    let mut pool = Pool::new(2);
    let table = view(&ROWS, &ONES, true, 1.0);
    let too_many = Err(StaticModelError::TooManyTokens { limit: MAX_TOKENS });
    if cfg!(miri) {
        // Under Miri, where each token takes milliseconds, the pool holds a few tokens and refuses the batch that
        // would pass the limit by one, before adding any of it.
        let held = 8;
        pool.add_tokens(&table, &tokens[..held], RowSums::scalar()).unwrap();
        let past = &tokens[..=MAX_TOKENS - held];
        assert_eq!(pool.add_tokens(&table, past, RowSums::scalar()), too_many);
        assert_eq!(pool.tokens(), held);
    } else {
        pool.add_tokens(&table, &tokens[..MAX_TOKENS], RowSums::scalar()).unwrap();
        assert_eq!(pool.add(&table, 0), too_many);
    }
}

#[test]
fn a_text_without_tokens_has_no_vector() {
    let table = view(&ROWS, &ONES, true, 1.0);
    assert_eq!(embed(&table, &[], RowSums::scalar()), Ok(None));
    let table = view(&ROWS, &ONES, false, 1.0);
    assert_eq!(embed(&table, &[], RowSums::scalar()), Ok(None));
}

#[test]
fn a_sum_of_norm_zero_has_no_vector() {
    let rows = [3i8, -4, -3, 4, 0, 0];
    let table = view(&rows, &ONES, true, 1.0);
    assert_eq!(embed(&table, &[2], RowSums::scalar()), Ok(None));
    assert_eq!(embed(&table, &[0, 1], RowSums::scalar()), Ok(None));
    assert_eq!(normalized(&[0, 0, 0]), None);
}

#[test]
fn a_model_without_normalization_divides_by_the_weights_and_the_scale() {
    // acc = (4, -4); the weights add up to 2 and the scale is 2.
    let out = embed(&view(&ROWS, &ONES, false, 2.0), &[0, 1], RowSums::scalar()).unwrap().unwrap();
    assert_eq!(out, [1.0, -1.0]);
    // A sum of zero is a vector of zeros, and weights that add up to zero give no vector.
    assert_eq!(unnormalized(&[0, 0], 2, 2.0), Some(vec![0.0, 0.0]));
    assert_eq!(unnormalized(&[0, 0], 0, 2.0), None);
}

#[test]
fn a_token_outside_the_vocabulary_is_refused() {
    assert_eq!(
        embed(&view(&ROWS, &ONES, true, 1.0), &[0, 3], RowSums::scalar()),
        Err(StaticModelError::TokenOutOfRange { token: 3, vocabulary: 3 })
    );
}

#[test]
fn a_table_view_needs_one_weight_per_row_and_a_positive_scale() {
    assert_eq!(
        StaticTableView::new(&ROWS, &ONES, 3, 1.0, true).err(),
        Some(StaticModelError::TableShape { values: 6, weights: 3, dimensions: 3 })
    );
    assert_eq!(
        StaticTableView::new(&ROWS, &ONES, 0, 1.0, true).err(),
        Some(StaticModelError::TableShape { values: 6, weights: 3, dimensions: 0 })
    );
    assert!(matches!(
        StaticTableView::new(&ROWS, &ONES, 2, 0.0, false),
        Err(StaticModelError::BadScale(_))
    ));
}

#[test]
fn the_pool_runs_in_steps_with_the_same_sum() {
    let table = view(&ROWS, &[2, 1, 1], true, 1.0);
    let mut steps = Pool::new(2);
    steps.add(&table, 0).unwrap();
    steps.add_tokens(&table, &[1, 2], RowSums::scalar()).unwrap();
    steps.add(&table, 1).unwrap();
    assert_eq!(steps.accumulators(), [8, -8]);
    assert_eq!(steps.tokens(), 4);
    assert_eq!(steps.weight_sum(), 5);
}

#[test]
fn the_vectors_are_the_bits_of_the_reference_tool() {
    let digest: String =
        teseladb_hash::sha256(ENCODE_CASES).iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(digest, ENCODE_CASES_SHA256);
    let file = SafeTensors::parse(ENCODE_CASES).unwrap();
    let rows: Vec<i8> = file.tensor("rows").unwrap().bytes().iter().map(|&b| b as i8).collect();
    let weights = file.tensor("weights").unwrap().bytes();
    let ones = vec![1u8; weights.len()];
    let scale = f32::from_le_bytes(file.tensor("scale").unwrap().bytes().try_into().unwrap());
    for i in 0..ENCODE_LISTS_RUN {
        let tokens: Vec<u32> = file
            .tensor(&format!("tokens_{i}"))
            .unwrap()
            .bytes()
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| u32::try_from(i32::from_le_bytes(*b)).unwrap())
            .collect();
        for (label, w) in [("weighted", weights), ("plain", &ones[..])] {
            for (kind, normalize) in [("normalized", true), ("unnormalized", false)] {
                let expected = file.tensor(&format!("{kind}_{label}_{i}")).unwrap().bytes();
                // Each kernel the CPU has gives the same bits (026 T074).
                for kernel in RowSums::available() {
                    let ours =
                        embed(&view(&rows, w, normalize, scale), &tokens, kernel).unwrap().unwrap();
                    let ours: Vec<u8> = ours.iter().flat_map(|v| v.to_le_bytes()).collect();
                    assert_eq!(ours, expected, "{kind} {label} list {i} {}", kernel.name());
                }
            }
        }
    }
}
