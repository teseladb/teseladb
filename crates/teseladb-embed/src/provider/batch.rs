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
        match announced {
            None => self,
            Some(a) => BatchLimits {
                max_texts: self.max_texts.min(a.max_texts),
                max_tokens: self.max_tokens.min(a.max_tokens),
            },
        }
    }
}

/// The tokens a text is estimated to take.
#[must_use]
pub fn estimate_tokens(text: &str) -> u64 {
    (text.len() as u64).div_ceil(BYTES_PER_TOKEN)
}

/// The batch that starts at `start` in `texts`: the consecutive texts that fit in `limits`, and always the first one
/// (a text whose tokens pass the limit goes alone). Empty when `start` is past the end.
#[must_use]
pub fn next_batch<S: AsRef<str>>(texts: &[S], start: usize, limits: BatchLimits) -> Range<usize> {
    if start >= texts.len() {
        return start..start;
    }
    let max_texts = limits.max_texts.max(1);
    let mut end = start + 1;
    let mut tokens = estimate_tokens(texts[start].as_ref());
    while end < texts.len() && end - start < max_texts {
        let next = tokens.saturating_add(estimate_tokens(texts[end].as_ref()));
        if next > limits.max_tokens {
            break;
        }
        tokens = next;
        end += 1;
    }
    start..end
}
