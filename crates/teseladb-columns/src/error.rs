//! The error of the columns and the result that carries it.

pub use crate::schema::ArrowError;

/// What a function of the columns gives: its value, or the error of the columns.
pub type Result<T> = std::result::Result<T, ArrowError>;
