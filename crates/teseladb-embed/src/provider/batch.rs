//! The batches of a job: consecutive texts, as many as the limits of texts and of tokens let in (`contracts/provider.md`,
//! `maxBatchTexts` and `maxBatchTokens`). The client uses the lesser of the configured limits and those the provider
//! announces, and estimates the tokens of each text as its UTF-8 bytes divided by 3, rounded up.

use std::ops::Range;

/// Bytes of UTF-8 per estimated token.
pub const BYTES_PER_TOKEN: u64 = 3;

/// How many texts and estimated tokens a batch takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BatchLimits {
    /// Most texts in a batch, at least 1.
    pub max_texts: usize,
    /// Most estimated tokens in a batch; a text alone may pass it.
    pub max_tokens: u64,
}

impl BatchLimits {
    /// The lesser of `self` and the limits a provider announces, each limit on its own.
    #[must_use]
    pub fn with_announced(self, announced: Option<BatchLimits>) -> BatchLimits {
        let _ = announced;
        self
    }
}

/// The tokens a text is estimated to take.
#[must_use]
pub fn estimate_tokens(text: &str) -> u64 {
    let _ = text;
    0
}

/// The batch that starts at `start` in `texts`: the consecutive texts that fit in `limits`, and always the first one
/// (a text whose tokens pass the limit goes alone). Empty when `start` is past the end.
#[must_use]
pub fn next_batch<S: AsRef<str>>(texts: &[S], start: usize, limits: BatchLimits) -> Range<usize> {
    let _ = (texts, limits);
    start..start
}
