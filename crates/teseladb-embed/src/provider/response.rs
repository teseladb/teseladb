//! The answer of an embeddings request (`contracts/provider.md`): `data` holds a vector per text with its `index`, as a
//! list of numbers or as the base64 of its little-endian 32-bit numbers, and `usage.total_tokens` the tokens used.
//!
//! The answer is refused whole when a vector has other dimensions, a value that is not a finite number, an index
//! repeated or outside the batch, or when there are fewer or more vectors than texts. Each vector goes to the place its
//! index names, whatever the order of `data`.

/// The largest answer the server reads; past it the connection is cut.
pub const MAX_RESPONSE_BYTES: usize = 64 << 20;
/// The most bytes of a provider's message an error's detail carries.
pub const MAX_DETAIL_BYTES: usize = 256;

/// The field of the vectors.
pub const FIELD_DATA: &str = "data";
/// The field of a vector.
pub const FIELD_EMBEDDING: &str = "embedding";
/// The field of a vector's place among the texts.
pub const FIELD_INDEX: &str = "index";
/// The field of what the request used.
pub const FIELD_USAGE: &str = "usage";
/// The field of the tokens used, in `usage`.
pub const FIELD_TOTAL_TOKENS: &str = "total_tokens";

/// Why an answer is refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResponseError {
    /// The body is not a JSON object with a list `data`.
    Malformed,
    /// A vector without an index, or with one outside the batch.
    BadIndex,
    /// Two vectors with the same index.
    RepeatedIndex(usize),
    /// Fewer or more vectors than texts.
    Count {
        /// Vectors in the answer.
        got: usize,
        /// Texts of the batch.
        want: usize,
    },
    /// A vector of other dimensions.
    Dimensions {
        /// Its index.
        index: usize,
        /// Its dimensions.
        got: usize,
    },
    /// A value that is not a number, or base64 that does not decode to whole 32-bit numbers.
    NotANumber {
        /// The index of its vector.
        index: usize,
    },
    /// A value that is not finite.
    NotFinite {
        /// The index of its vector.
        index: usize,
    },
}

impl std::fmt::Display for ResponseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

/// The vectors of an answer, in the order of the texts, and the tokens it declares.
#[derive(Clone, Debug, PartialEq)]
pub struct Embeddings {
    /// One vector per text.
    pub vectors: Vec<Vec<f32>>,
    /// `usage.total_tokens`, 0 without it.
    pub tokens: u64,
}

/// Reads the answer to a batch of `texts` texts whose vectors have `dimensions` dimensions.
///
/// # Errors
///
/// The [`ResponseError`] of the first check that fails.
pub fn parse_embeddings(
    body: &[u8],
    texts: usize,
    dimensions: u32,
) -> Result<Embeddings, ResponseError> {
    let _ = (body, texts, dimensions);
    Err(ResponseError::Malformed)
}

/// The detail of a provider's error: its status code and up to [`MAX_DETAIL_BYTES`] of its message, cut at a
/// character, with control characters left out. Never the request, its headers or a key.
#[must_use]
pub fn detail(status: u16, body: &[u8]) -> String {
    let _ = body;
    format!("{status}")
}
