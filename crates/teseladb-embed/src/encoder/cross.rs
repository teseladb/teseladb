//! The cross encoder (stub of 026 T322).

use std::fmt;

use super::input::{Prefixes, TextTokenizer};
use crate::import::ScoreActivation;
use crate::tokenizer::stream::Scratch;

/// How a pair over the most tokens of the model is cut.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PairTruncation {
    /// The longer text first.
    LongestFirst,
    /// The second text only.
    OnlySecond,
}

/// Why a pair cannot be cut.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PairError {
    /// The second text is not long enough.
    SecondTooShort {
        /// Its tokens.
        second: usize,
        /// The tokens to remove.
        remove: usize,
    },
}

impl fmt::Display for PairError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for PairError {}

/// A pair as written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PairIds {
    /// Where the second text starts.
    pub second: usize,
    /// Whether it was cut.
    pub truncated: bool,
}

/// The tokens kept.
///
/// # Errors
///
/// [`PairError`].
pub fn pair_lengths(
    first: usize,
    second: usize,
    _room: usize,
    _truncation: PairTruncation,
) -> Result<(usize, usize), PairError> {
    Ok((first, second))
}

/// What the input of a pair takes from the model.
#[derive(Clone, Copy)]
pub struct PairInput<'a> {
    /// The tokenizer, with its template.
    pub tokenizer: &'a dyn TextTokenizer,
    /// The prefixes.
    pub prefixes: Prefixes<'a>,
    /// The most tokens of a pair.
    pub max_tokens: usize,
    /// How a pair is cut.
    pub truncation: PairTruncation,
}

/// The ids of a pair.
///
/// # Errors
///
/// [`PairError`].
pub fn encode_pair(
    _input: &PairInput<'_>,
    _query: &str,
    _text: &str,
    _scratch: &mut Scratch,
    out: &mut Vec<u32>,
) -> Result<PairIds, PairError> {
    out.clear();
    Ok(PairIds { second: 0, truncated: false })
}

/// The score after the activation.
#[must_use]
pub fn activate(_activation: ScoreActivation, logit: f32) -> f32 {
    logit
}

/// The scores of an output.
///
/// # Errors
///
/// A shape other than (batch, 1).
pub fn read_scores(
    _values: &[f32],
    _dims: &[usize],
    _batch: usize,
    _activation: ScoreActivation,
    out: &mut Vec<f32>,
) -> Result<(), String> {
    out.clear();
    Ok(())
}
