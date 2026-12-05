//! The `array` strategy (026 T127, FR-022, FR-034): each string of an array is a passage, with its index in the
//! array as its ordinal and its offsets within the element. An element that is not a string (`None` here) and an
//! empty string give no passage and keep their index. An element longer than the model is one passage all the same:
//! the embedding cuts it as it cuts a text without chunking, so the strategy reads no parameter. The cap of passages
//! per document applies.

use super::{Chunked, MAX_PASSAGES_PER_DOCUMENT, Passage};

/// One passage per non-empty string of `items`, `None` standing for an element of another type.
pub fn chunk_array<'v>(items: impl IntoIterator<Item = Option<&'v str>>) -> Chunked {
    let mut out = Chunked::default();
    for (index, item) in items.into_iter().enumerate() {
        let Some(text) = item.filter(|t| !t.is_empty()) else {
            continue;
        };
        if out.passages.len() == MAX_PASSAGES_PER_DOCUMENT {
            out.dropped += 1;
            continue;
        }
        let ordinal = u32::try_from(index).unwrap_or(u32::MAX);
        out.passages.push(Passage { ordinal, start: 0, end: text.len() });
    }
    out
}
