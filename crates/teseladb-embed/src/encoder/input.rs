//! The native input (`contracts/encoder.md`, «Qué ejecuta»).

use std::fmt;

use teseladb_infer::tensor::{DataType, JobMemory, Tensor, TensorError};

use crate::tokenizer::stream::Scratch;

/// The tokenizer of a model of level 2 as the input step takes it.
pub trait TextTokenizer {
    /// Appends the ids of `text` without special tokens, at most `max_tokens`; whether the text was cut.
    fn encode(
        &self,
        text: &str,
        max_tokens: usize,
        scratch: &mut Scratch,
        out: &mut Vec<u32>,
    ) -> bool;
    /// The special tokens before and after a text.
    fn special_tokens(&self) -> (&[u32], &[u32]);
}

/// A tokenizer with the special tokens of its model around each text.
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

/// The prefixes of a model.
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
        let _ = role;
        ""
    }
}

/// Puts in `out` the ids of `prefix` and `text`; whether the text was cut.
pub fn encode_text(
    tokenizer: &dyn TextTokenizer,
    prefix: &str,
    text: &str,
    max_tokens: usize,
    scratch: &mut Scratch,
    out: &mut Vec<u32>,
) -> bool {
    let _ = (tokenizer, prefix, text, max_tokens, scratch);
    out.clear();
    false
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

/// A token input of the graph.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GraphInput {
    /// What it receives.
    pub role: TokenInput,
    /// Its element type.
    pub dtype: DataType,
}

/// Why the token tensors of a batch cannot be written.
#[derive(Clone, Debug, PartialEq)]
pub enum InputError {
    /// The memory of the job.
    Tensor(TensorError),
}

impl fmt::Display for InputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            InputError::Tensor(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for InputError {}

/// The token tensors of a batch.
///
/// # Errors
///
/// [`InputError`].
pub fn batch_tensors(
    inputs: &[GraphInput],
    texts: &[&[u32]],
    tokens: usize,
    padding: u32,
    memory: &mut JobMemory,
) -> Result<Vec<Tensor<'static>>, InputError> {
    let _ = (inputs, texts, tokens, padding, memory);
    Ok(Vec::new())
}
