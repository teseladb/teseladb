//! The added tokens (026 T068, FR-019): special tokens such as `[MASK]` that the reference finds in the raw text before
//! it normalizes anything, leftmost first and the longest at a position, and that cut the text into parts tokenized
//! one by one. Every model of the list has a handful, none normalized, none bound to word edges; they are compared
//! byte by byte at each character.

use std::fmt;

/// An added token: its text and its id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AddedToken<'a> {
    /// The text that stands for it in the raw input.
    pub content: &'a str,
    /// Its id.
    pub id: u32,
}

/// Why a list of added tokens is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddedTokenError {
    /// The token at `index` has no text.
    Empty {
        /// Its position in the list.
        index: usize,
    },
}

impl fmt::Display for AddedTokenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty { index } => write!(f, "added token {index} has no text"),
        }
    }
}

impl std::error::Error for AddedTokenError {}

/// The added tokens of a model.
#[derive(Debug, Clone, Copy)]
pub struct AddedTokens<'a> {
    tokens: &'a [AddedToken<'a>],
}

impl<'a> AddedTokens<'a> {
    /// The list, checked: no token is empty.
    pub fn new(tokens: &'a [AddedToken<'a>]) -> Result<Self, AddedTokenError> {
        if let Some(index) = tokens.iter().position(|t| t.content.is_empty()) {
            return Err(AddedTokenError::Empty { index });
        }
        Ok(Self { tokens })
    }

    /// The longest token that starts at byte `pos` of `text`: its length in bytes and its id.
    pub fn match_at(&self, text: &str, pos: usize) -> Option<(usize, u32)> {
        let rest = text.as_bytes().get(pos..)?;
        let mut best: Option<(usize, u32)> = None;
        for token in self.tokens {
            let content = token.content.as_bytes();
            if rest.starts_with(content) && best.is_none_or(|b| content.len() > b.0) {
                best = Some((content.len(), token.id));
            }
        }
        best
    }

    /// The first byte at or after `from` and before `to` of `text` where a token starts, if any.
    pub fn next_match(&self, text: &str, from: usize, to: usize) -> Option<usize> {
        if self.tokens.is_empty() {
            return None;
        }
        let to = to.min(text.len());
        let bytes = text.as_bytes();
        (from..to).find(|&at| {
            self.tokens.iter().any(|t| t.content.as_bytes()[0] == bytes[at])
                && text.is_char_boundary(at)
                && self.match_at(text, at).is_some()
        })
    }
}
