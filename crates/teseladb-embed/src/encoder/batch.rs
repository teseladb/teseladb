//! The batches of a job (`contracts/encoder.md`, «Lotes»).

/// A batch: the texts it takes, by their position in the job, and the tokens of each with its padding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Batch {
    /// The texts, by position in the job, from the longest.
    pub texts: Vec<usize>,
    /// The tokens of every text of the batch with its padding.
    pub tokens: usize,
}

/// The tokens of a batch whose longest text has `longest`.
#[must_use]
pub fn padded_tokens(longest: usize) -> usize {
    longest
}

/// The batches of texts of `lengths` tokens.
#[must_use]
pub fn plan_batches(lengths: &[usize]) -> Vec<Batch> {
    let _ = lengths;
    Vec::new()
}
