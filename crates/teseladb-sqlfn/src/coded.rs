//! The errors with a code of their own that a statement fails with (025 FR-034, FR-035, FR-044, FR-055; 026 FR-051):
//! the code and the name the client sees, and the text. The operators raise theirs in `teseladb-sqlexec` (`error.rs`);
//! a function raises its own here, as the vector functions' `EmbeddingDimensionMismatch`.

use std::fmt;

/// An error with the code and the name the client sees.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodedError {
    /// The numeric code.
    pub code: i32,
    /// The name of the code.
    pub name: &'static str,
    /// What happened.
    pub message: String,
    /// Whether the client may run the statement again (`RetryableError`).
    pub retryable: bool,
}

impl fmt::Display for CodedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({}): {}", self.name, self.code, self.message)
    }
}

impl std::error::Error for CodedError {}
