//! The chunker run in steps (026 T128).

use super::{ChunkConfig, Passage, TokenCounter};

/// The passages of a text and those left out past the cap.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Chunked {
    /// The passages kept.
    pub passages: Vec<Passage>,
    /// Passages past [`super::MAX_PASSAGES_PER_DOCUMENT`].
    pub dropped: usize,
}

/// A text being chunked in steps.
#[derive(Debug)]
pub struct Chunker;

/// The passages of the whole of `text`.
pub fn chunk_text(_text: &str, _config: &ChunkConfig, _counter: &mut impl TokenCounter) -> Chunked {
    Chunked::default()
}
