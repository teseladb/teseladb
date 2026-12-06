//! The cross encoder of level 2 (026 FR-086, `contracts/encoder.md`, «Tipos de salida», and `contracts/rerank.md`):
//! the native input of a pair of query and text, and the score of the graph's output.
//!
//! A pair is written as the reference tokenizer writes it: the query with the prefix of a query and the text with the
//! prefix of a document are tokenized apart, without special tokens, and go into the model's template, `before A
//! separator B after` (`[CLS] A [SEP] B [SEP]` for a template of one start token and one separator, `<s> A </s></s> B
//! </s>` for one whose separator between the texts is two tokens). The token types are 0 up to the separator, included,
//! and 1 from the text to the end, as the template of the reference gives them to the second text.
//!
//! A pair over `maxTokens` is cut before the special tokens are added, with the room they leave, by the reference's
//! `truncate_encodings`: `longest_first`, which the reference cross encoder asks for, keeps the shorter text whole when
//! the longer one can take the rest of the room and otherwise splits the room in halves, the extra token of an odd room
//! to the longer text (to the second when both are as long); `only_second` cuts only the text and refuses a pair whose
//! text would keep no token. Each text keeps its first tokens.
//!
//! The graph gives one logit per pair, an output of shape (batch, 1); the score is the logit through the model's
//! `scoreActivation`, `identity` or `sigmoid`, in `f32`.

use std::fmt;

use super::input::{Prefixes, TextTokenizer};
use crate::import::ScoreActivation;
use crate::tokenizer::stream::Scratch;

/// How a pair over the most tokens of the model is cut, as the strategies of the reference tokenizer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PairTruncation {
    /// `longest_first`: the longer text first, both in halves when neither fits in half the room.
    LongestFirst,
    /// `only_second`: the text only, which must keep a token.
    OnlySecond,
}

/// Why a pair cannot be cut.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PairError {
    /// With `only_second`, the text has no more tokens than the pair must lose.
    SecondTooShort {
        /// The tokens of the text.
        second: usize,
        /// The tokens the pair must lose.
        remove: usize,
    },
}

impl fmt::Display for PairError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PairError::SecondTooShort { second, remove } => write!(
                f,
                "the pair must lose {remove} tokens and its text has only {second} to cut"
            ),
        }
    }
}

impl std::error::Error for PairError {}

/// A pair as the input step wrote it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PairIds {
    /// The first token of type 1: where the text starts by default ([`TextTokenizer::second_type_from`]), the length
    /// of the pair for a template without tokens of type 1.
    pub second: usize,
    /// Whether the query or the text was cut.
    pub truncated: bool,
}

/// The tokens a pair of `first` and `second` tokens keeps of each text with `room` tokens for both, by the
/// reference's `truncate_encodings`.
///
/// # Errors
///
/// [`PairError::SecondTooShort`] with [`PairTruncation::OnlySecond`] when the text cannot lose what the pair must.
pub fn pair_lengths(
    first: usize,
    second: usize,
    room: usize,
    truncation: PairTruncation,
) -> Result<(usize, usize), PairError> {
    if first + second <= room {
        return Ok((first, second));
    }
    match truncation {
        PairTruncation::OnlySecond => {
            let remove = first + second - room;
            if second > remove {
                Ok((first, second - remove))
            } else {
                Err(PairError::SecondTooShort { second, remove })
            }
        }
        PairTruncation::LongestFirst => {
            // n1 is the shorter text; the longer one may take what it leaves.
            let swap = first > second;
            let mut n1 = first.min(second);
            let mut n2 = if n1 > room { n1 } else { n1.max(room - n1) };
            if n1 + n2 > room {
                n1 = room / 2;
                n2 = n1 + room % 2;
            }
            let (kept_first, kept_second) = if swap { (n2, n1) } else { (n1, n2) };
            Ok((kept_first.min(first), kept_second.min(second)))
        }
    }
}

/// What the input of a pair takes from the model.
#[derive(Clone, Copy)]
pub struct PairInput<'a> {
    /// The tokenizer, with its template.
    pub tokenizer: &'a dyn TextTokenizer,
    /// The prefixes: of a query before the query, of a document before the text.
    pub prefixes: Prefixes<'a>,
    /// The most tokens of a pair, its special tokens included.
    pub max_tokens: usize,
    /// How a pair over them is cut.
    pub truncation: PairTruncation,
}

/// The ids of `prefix` followed by `text`, whole.
fn segment(
    tokenizer: &dyn TextTokenizer,
    prefix: &str,
    text: &str,
    scratch: &mut Scratch,
) -> Vec<u32> {
    let mut out = Vec::new();
    if prefix.is_empty() {
        tokenizer.encode(text, usize::MAX, scratch, &mut out);
    } else {
        let mut whole = String::with_capacity(prefix.len() + text.len());
        whole.push_str(prefix);
        whole.push_str(text);
        tokenizer.encode(&whole, usize::MAX, scratch, &mut out);
    }
    out
}

/// Puts in `out` the ids of the pair `query`, `text` in the template of the model, cut to its most tokens.
///
/// # Errors
///
/// [`PairError`] when the pair cannot be cut with the strategy of `input`; `out` is then empty.
pub fn encode_pair(
    input: &PairInput<'_>,
    query: &str,
    text: &str,
    scratch: &mut Scratch,
    out: &mut Vec<u32>,
) -> Result<PairIds, PairError> {
    out.clear();
    let tokenizer = input.tokenizer;
    let first = segment(tokenizer, input.prefixes.query, query, scratch);
    let second = segment(tokenizer, input.prefixes.document, text, scratch);
    let (before, after) = tokenizer.special_tokens();
    let separator = tokenizer.pair_separator();
    let room = input.max_tokens.saturating_sub(before.len() + separator.len() + after.len());
    let (n1, n2) = pair_lengths(first.len(), second.len(), room, input.truncation)?;
    out.extend_from_slice(before);
    out.extend_from_slice(&first[..n1]);
    let separator_at = out.len();
    out.extend_from_slice(separator);
    out.extend_from_slice(&second[..n2]);
    out.extend_from_slice(after);
    let over = out.len() > input.max_tokens;
    out.truncate(input.max_tokens);
    let type_one = tokenizer.second_type_from().map_or(out.len(), |k| separator_at + k);
    Ok(PairIds {
        second: type_one.min(out.len()),
        truncated: n1 < first.len() || n2 < second.len() || over,
    })
}

/// The score of `logit` through `activation`.
#[must_use]
pub fn activate(activation: ScoreActivation, logit: f32) -> f32 {
    match activation {
        ScoreActivation::Identity => logit,
        ScoreActivation::Sigmoid => 1.0 / (1.0 + (-logit).exp()),
    }
}

/// The scores of a batch of `batch` pairs from the values of the graph's output, of shape `dims`.
///
/// # Errors
///
/// An output of another shape than (batch, 1), with the shape it had.
pub fn read_scores(
    values: &[f32],
    dims: &[usize],
    batch: usize,
    activation: ScoreActivation,
    out: &mut Vec<f32>,
) -> Result<(), String> {
    out.clear();
    if dims != [batch, 1] || values.len() != batch {
        return Err(format!("an output of shape {dims:?} for a batch of {batch} pairs"));
    }
    out.extend(values.iter().map(|&logit| activate(activation, logit)));
    Ok(())
}
