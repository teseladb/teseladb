//! The blocks of Markdown and HTML (026 T126).

use super::Format;

/// A block of a text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Block {
    /// First byte.
    pub start: usize,
    /// Byte after the last.
    pub end: usize,
    /// Whether it is a heading.
    pub heading: bool,
}

/// The blocks of `text`.
pub fn blocks(_text: &str, _format: Format) -> Vec<Block> {
    Vec::new()
}
