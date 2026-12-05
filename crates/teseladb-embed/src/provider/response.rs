//! The answer of an embeddings request (`contracts/provider.md`): `data` holds a vector per text with its `index`, as a
//! list of numbers or as the base64 of its little-endian 32-bit numbers, and `usage.total_tokens` the tokens used.
//!
//! The answer is refused whole when a vector has other dimensions, a value that is not a finite number, an index
//! repeated or outside the batch, or when there are fewer or more vectors than texts. Each vector goes to the place its
//! index names, whatever the order of `data`.

use teseladb_json::Value;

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
    let limits = teseladb_json::Limits { max_depth: 16, max_size: MAX_RESPONSE_BYTES };
    let root = teseladb_json::parse_with(body, limits).map_err(|_| ResponseError::Malformed)?;
    let data = root.get(FIELD_DATA).and_then(Value::as_array).ok_or(ResponseError::Malformed)?;
    if data.len() != texts {
        return Err(ResponseError::Count { got: data.len(), want: texts });
    }
    let mut vectors: Vec<Option<Vec<f32>>> = vec![None; texts];
    for item in data {
        let index = item
            .get(FIELD_INDEX)
            .and_then(Value::as_u64)
            .and_then(|i| usize::try_from(i).ok())
            .filter(|i| *i < texts)
            .ok_or(ResponseError::BadIndex)?;
        if vectors[index].is_some() {
            return Err(ResponseError::RepeatedIndex(index));
        }
        let vector = read_vector(item.get(FIELD_EMBEDDING), index)?;
        if vector.len() != dimensions as usize {
            return Err(ResponseError::Dimensions { index, got: vector.len() });
        }
        if !vector.iter().all(|x| x.is_finite()) {
            return Err(ResponseError::NotFinite { index });
        }
        vectors[index] = Some(vector);
    }
    let tokens = root
        .get(FIELD_USAGE)
        .and_then(|u| u.get(FIELD_TOTAL_TOKENS))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    // `data` has as many items as texts and no index twice, so every place is filled.
    let vectors = vectors.into_iter().map(Option::unwrap_or_default).collect();
    Ok(Embeddings { vectors, tokens })
}

/// The vector of one item: a list of numbers, or the base64 of its little-endian 32-bit numbers.
fn read_vector(value: Option<&Value>, index: usize) -> Result<Vec<f32>, ResponseError> {
    let not_a_number = ResponseError::NotANumber { index };
    match value {
        Some(Value::Array(items)) => items
            .iter()
            .map(|v| match v {
                // The list's numbers are 32-bit ones written in decimal; one past the range of f32 becomes an
                // infinity, which the check of finite values refuses.
                Value::Number(n) => Ok(n.as_f64() as f32),
                _ => Err(not_a_number.clone()),
            })
            .collect(),
        Some(Value::String(text)) => {
            let bytes = decode_base64(text).ok_or_else(|| not_a_number.clone())?;
            let (numbers, rest) = bytes.as_chunks::<4>();
            if !rest.is_empty() {
                return Err(not_a_number);
            }
            Ok(numbers.iter().map(|c| f32::from_le_bytes(*c)).collect())
        }
        _ => Err(not_a_number),
    }
}

/// The value of a base64 character (RFC 4648, section 4).
fn sextet(c: u8) -> Option<u32> {
    let v = match c {
        b'A'..=b'Z' => c - b'A',
        b'a'..=b'z' => c - b'a' + 26,
        b'0'..=b'9' => c - b'0' + 52,
        b'+' => 62,
        b'/' => 63,
        _ => return None,
    };
    Some(u32::from(v))
}

/// The bytes of base64 `text` with its padding (RFC 4648, section 4); `None` for text that is not base64.
fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let (quads, rest) = text.as_bytes().as_chunks::<4>();
    if !rest.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(quads.len() * 3);
    for (n, quad) in quads.iter().enumerate() {
        let last = n + 1 == quads.len();
        let pad = quad.iter().rev().take_while(|c| **c == b'=').count();
        if pad > 2 || (pad > 0 && !last) {
            return None;
        }
        let mut word = 0u32;
        for c in &quad[..4 - pad] {
            word = (word << 6) | sextet(*c)?;
        }
        word <<= 6 * pad as u32;
        let bytes = word.to_be_bytes();
        out.extend_from_slice(&bytes[1..4 - pad]);
    }
    Some(out)
}

/// The detail of a provider's error: its status code and up to [`MAX_DETAIL_BYTES`] of its message, cut at a
/// character, with control characters left out. Never the request, its headers or a key.
#[must_use]
pub fn detail(status: u16, body: &[u8]) -> String {
    let text = String::from_utf8_lossy(body);
    let mut message = String::new();
    for c in text.chars().filter(|c| !c.is_control()) {
        if message.len() + c.len_utf8() > MAX_DETAIL_BYTES {
            break;
        }
        message.push(c);
    }
    let message = message.trim();
    if message.is_empty() { status.to_string() } else { format!("{status}: {message}") }
}
