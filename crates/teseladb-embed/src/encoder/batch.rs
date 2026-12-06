//! The batches of a job (`contracts/encoder.md`, «Lotes»; 026 FR-125).
//!
//! The texts are sorted by their number of tokens, from the longest as the reference sorts them (stable, so texts of
//! the same length keep their order), and taken in that order into batches. A batch is padded to the length of its
//! first text, the longest, rounded up to the next multiple of [`PAD_MULTIPLE`], so that a model sees few shapes of
//! input and its plans of memory are reused. A text goes into the batch while the batch keeps to [`MAX_BATCH_TEXTS`]
//! texts and to [`MAX_BATCH_TOKENS`] tokens with the padding; otherwise it starts the next batch. A text alone is
//! always a batch: the longest a model takes (8,192 tokens) is under the cap of tokens.

use super::{MAX_BATCH_TEXTS, MAX_BATCH_TOKENS, PAD_MULTIPLE};

/// A batch: the texts it takes, by their position in the job, and the tokens of each with its padding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Batch {
    /// The texts, by position in the job, from the longest.
    pub texts: Vec<usize>,
    /// The tokens of every text of the batch with its padding.
    pub tokens: usize,
}

/// The tokens of a batch whose longest text has `longest`: the next multiple of [`PAD_MULTIPLE`], at least one.
#[must_use]
pub fn padded_tokens(longest: usize) -> usize {
    longest.max(1).div_ceil(PAD_MULTIPLE) * PAD_MULTIPLE
}

/// The batches of the texts of a job, whose numbers of tokens are `lengths`.
#[must_use]
pub fn plan_batches(lengths: &[usize]) -> Vec<Batch> {
    let mut order: Vec<usize> = (0..lengths.len()).collect();
    order.sort_by_key(|&t| std::cmp::Reverse(lengths[t]));
    let mut batches: Vec<Batch> = Vec::new();
    for t in order {
        let fits = batches.last().is_some_and(|b| {
            b.texts.len() < MAX_BATCH_TEXTS && (b.texts.len() + 1) * b.tokens <= MAX_BATCH_TOKENS
        });
        match batches.last_mut() {
            Some(b) if fits => b.texts.push(t),
            _ => batches.push(Batch { texts: vec![t], tokens: padded_tokens(lengths[t]) }),
        }
    }
    batches
}
