//! The `array` strategy (026 T127).

use super::{ChunkConfig, Chunked};

/// One passage per string of `items`.
pub fn chunk_array<'v>(
    _items: impl IntoIterator<Item = Option<&'v str>>,
    _config: &ChunkConfig,
) -> Chunked {
    Chunked::default()
}
