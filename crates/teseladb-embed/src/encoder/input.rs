//! The native input (`contracts/encoder.md`, «Qué ejecuta» and «Parámetros del ejecutor `graph`»; 026 FR-080,
//! FR-125).
//!
//! A text gets the prefix of its role (query or document) in front, and the tokenizer of the model cuts the whole into
//! ids. The special tokens of the model's template go around them, and the cut to `maxTokens` keeps both ends: the
//! text gets the room the special tokens leave, as the reference truncates the sequence before it adds them. The
//! tokenizer comes in through [`TextTokenizer`], which the stream tokenizer of [`crate::tokenizer::stream`]
//! implements and each algorithm of level 2 plugs into.
//!
//! The token tensors of a batch are `(texts, tokens)` in the type each input of the graph declares, `i64` or `i32`:
//! the ids with the padding token after each text, the mask at 1 on the tokens and 0 on the padding, and the token
//! types when the graph takes them: 0, and 1 on the second text of a pair of a cross encoder ([`super::cross`]). Their memory is reserved from the job's ([`JobMemory`]): a batch that does
//! not fit reserves nothing.

use std::fmt;

use teseladb_infer::tensor::{DataType, JobMemory, ShapeError, Tensor, TensorError, TensorShape};

use crate::tokenizer::stream::{Scratch, Tokenizer};

/// The tokenizer of a model of level 2 as the input step takes it.
pub trait TextTokenizer {
    /// Appends to `out` the ids of `text` without special tokens, at most `max_tokens`; whether the text was cut.
    fn encode(
        &self,
        text: &str,
        max_tokens: usize,
        scratch: &mut Scratch,
        out: &mut Vec<u32>,
    ) -> bool;

    /// The special tokens the model's template puts before and after a text.
    fn special_tokens(&self) -> (&[u32], &[u32]);

    /// The special tokens the model's template puts between the two texts of a pair: by default the ones after a
    /// text, as the template of one start token and one separator (`[CLS] A [SEP] B [SEP]`).
    fn pair_separator(&self) -> &[u32] {
        self.special_tokens().1
    }

    /// Where the tokens of type 1 of a pair start, counted from the first token of [`TextTokenizer::pair_separator`]:
    /// by default after it, on the second text, as `[CLS] A [SEP] B:1 [SEP]:1` gives them; `None` for a template whose
    /// tokens are all of type 0.
    fn second_type_from(&self) -> Option<usize> {
        Some(self.pair_separator().len())
    }
}

/// The stream tokenizer, whose template has no special tokens: the caps it was built with cut first, then
/// `max_tokens`.
impl TextTokenizer for Tokenizer<'_> {
    fn encode(
        &self,
        text: &str,
        max_tokens: usize,
        scratch: &mut Scratch,
        out: &mut Vec<u32>,
    ) -> bool {
        let start = out.len();
        let summary = Tokenizer::encode(self, text, scratch, out);
        let over = out.len() - start > max_tokens;
        out.truncate(start + max_tokens);
        summary.truncated || over
    }

    fn special_tokens(&self) -> (&[u32], &[u32]) {
        (&[], &[])
    }
}

/// A tokenizer with the special tokens of its model's template around each text.
#[derive(Clone, Debug)]
pub struct WithSpecialTokens<T> {
    /// The tokenizer.
    pub tokenizer: T,
    /// The special tokens before a text.
    pub before: Vec<u32>,
    /// The special tokens after a text.
    pub after: Vec<u32>,
}

impl<T: TextTokenizer> TextTokenizer for WithSpecialTokens<T> {
    fn encode(
        &self,
        text: &str,
        max_tokens: usize,
        scratch: &mut Scratch,
        out: &mut Vec<u32>,
    ) -> bool {
        self.tokenizer.encode(text, max_tokens, scratch, out)
    }

    fn special_tokens(&self) -> (&[u32], &[u32]) {
        (&self.before, &self.after)
    }
}

/// Whether a text is a query or a document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// A query.
    Query,
    /// A document.
    Document,
}

/// The prefixes of a model, from its descriptor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Prefixes<'a> {
    /// Of a query.
    pub query: &'a str,
    /// Of a document.
    pub document: &'a str,
}

impl<'a> Prefixes<'a> {
    /// The prefix of `role`.
    #[must_use]
    pub fn of(self, role: Role) -> &'a str {
        match role {
            Role::Query => self.query,
            Role::Document => self.document,
        }
    }
}

/// Puts in `out` the ids of `prefix` followed by `text`, between the special tokens of the tokenizer and cut to
/// `max_tokens`; whether the text was cut.
pub fn encode_text(
    tokenizer: &dyn TextTokenizer,
    prefix: &str,
    text: &str,
    max_tokens: usize,
    scratch: &mut Scratch,
    out: &mut Vec<u32>,
) -> bool {
    out.clear();
    let (before, after) = tokenizer.special_tokens();
    let room = max_tokens.saturating_sub(before.len() + after.len());
    out.extend_from_slice(before);
    let cut = if prefix.is_empty() {
        tokenizer.encode(text, room, scratch, out)
    } else {
        let mut whole = String::with_capacity(prefix.len() + text.len());
        whole.push_str(prefix);
        whole.push_str(text);
        tokenizer.encode(&whole, room, scratch, out)
    };
    out.extend_from_slice(after);
    let over = out.len() > max_tokens;
    out.truncate(max_tokens);
    cut || over
}

/// What a token input of the graph receives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenInput {
    /// The token identifiers.
    Ids,
    /// The attention mask.
    Mask,
    /// The token types.
    TokenTypes,
}

/// A token input of the graph, in the order of the graph's inputs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GraphInput {
    /// What it receives.
    pub role: TokenInput,
    /// Its element type, `i64` or `i32`.
    pub dtype: DataType,
}

/// Why the token tensors of a batch cannot be written.
#[derive(Clone, Debug, PartialEq)]
pub enum InputError {
    /// A tensor that does not fit in the memory of the job.
    Tensor(TensorError),
    /// A shape out of range.
    Shape(ShapeError),
    /// An input of another type than `i64` and `i32`.
    InputType(DataType),
    /// A token id over the range of an `i32` input.
    TokenRange(u32),
}

impl fmt::Display for InputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            InputError::Tensor(e) => write!(f, "{e}"),
            InputError::Shape(e) => write!(f, "{e}"),
            InputError::InputType(t) => {
                write!(f, "a token input of type {t}, where the encoder writes int64 or int32")
            }
            InputError::TokenRange(id) => write!(f, "token {id} does not fit an int32 input"),
        }
    }
}

impl std::error::Error for InputError {}

/// The texts of a batch as the token tensors take them.
struct TokenBatch<'b> {
    texts: &'b [&'b [u32]],
    /// Where the second text of each pair starts; empty for single texts.
    seconds: &'b [usize],
    tokens: usize,
    padding: u32,
}

/// The value of input `role` at token `i` of `text`, whose tokens from `second` on are of type 1.
fn value(role: TokenInput, text: &[u32], second: usize, i: usize, padding: u32) -> i64 {
    match (role, text.get(i)) {
        (TokenInput::Ids, Some(&id)) => i64::from(id),
        (TokenInput::Ids, None) => i64::from(padding),
        (TokenInput::Mask, token) => i64::from(token.is_some()),
        (TokenInput::TokenTypes, token) => i64::from(token.is_some() && i >= second),
    }
}

/// The tensor of one input: `(texts, tokens)`.
fn input_tensor(
    input: GraphInput,
    batch: &TokenBatch<'_>,
    memory: &mut JobMemory,
) -> Result<Tensor<'static>, InputError> {
    let (tokens, padding) = (batch.tokens, batch.padding);
    let shape = TensorShape::new(&[batch.texts.len(), tokens]).map_err(InputError::Shape)?;
    let bytes = shape.size().map_err(InputError::Shape)?.saturating_mul(input.dtype.size());
    memory.check(bytes).map_err(InputError::Tensor)?;
    let values = batch.texts.iter().enumerate().flat_map(|(row, t)| {
        let second = batch.seconds.get(row).copied().unwrap_or(usize::MAX);
        (0..tokens).map(move |i| value(input.role, t, second, i, padding))
    });
    let tensor = match input.dtype {
        DataType::I64 => Tensor::from_vec(shape, values.collect(), memory),
        DataType::I32 => {
            let narrow = values
                .map(|v| i32::try_from(v).map_err(|_| InputError::TokenRange(v as u32)))
                .collect::<Result<Vec<i32>, _>>()?;
            Tensor::from_vec(shape, narrow, memory)
        }
        other => return Err(InputError::InputType(other)),
    };
    tensor.map_err(InputError::Tensor)
}

/// The token tensors of a batch, one per input of the graph in its order: `texts` padded to `tokens` with `padding`,
/// reserved from `memory`.
///
/// # Errors
///
/// [`InputError`] for an input of another type, a token id an `i32` cannot hold or a batch over the memory of the job;
/// nothing stays reserved then.
pub fn batch_tensors(
    inputs: &[GraphInput],
    texts: &[&[u32]],
    tokens: usize,
    padding: u32,
    memory: &mut JobMemory,
) -> Result<Vec<Tensor<'static>>, InputError> {
    tensors_of(inputs, &TokenBatch { texts, seconds: &[], tokens, padding }, memory)
}

/// The token tensors of a batch of pairs: as [`batch_tensors`], with the token types at 1 from `seconds[i]`, where the
/// second text of pair `i` starts, to its last token, and at 0 before and on the padding.
///
/// # Errors
///
/// As [`batch_tensors`].
pub fn pair_batch_tensors(
    inputs: &[GraphInput],
    texts: &[&[u32]],
    seconds: &[usize],
    tokens: usize,
    padding: u32,
    memory: &mut JobMemory,
) -> Result<Vec<Tensor<'static>>, InputError> {
    tensors_of(inputs, &TokenBatch { texts, seconds, tokens, padding }, memory)
}

/// The tensors of `inputs` for `batch`; nothing stays reserved when one fails.
fn tensors_of(
    inputs: &[GraphInput],
    batch: &TokenBatch<'_>,
    memory: &mut JobMemory,
) -> Result<Vec<Tensor<'static>>, InputError> {
    let mut out = Vec::with_capacity(inputs.len());
    for &input in inputs {
        match input_tensor(input, batch, memory) {
            Ok(t) => out.push(t),
            Err(e) => {
                for t in out {
                    t.release(memory);
                }
                return Err(e);
            }
        }
    }
    Ok(out)
}
