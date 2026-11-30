//! The pieces of a range a SQL fragment reads (025 FR-045, T102 in part): the range's span cut at the block bounds of
//! its published view, each piece with at most [`MAX_PIECE_BYTES`] of data blocks, in key order. A fragment reads one
//! piece at a time and each piece is a chunk of its exchange, which its receiver hands on whole: the coordinator holds
//! at most a piece of each fragment, not a whole range. Without a view (the range is led elsewhere, or not published
//! yet) the span is one piece.

use teseladb_io::peer::KeySpan;
use teseladb_range::view::RangeView;

/// The most bytes of data blocks a piece covers (FR-045).
pub const MAX_PIECE_BYTES: u64 = 64 << 20;

/// The pieces of at most [`MAX_PIECE_BYTES`] that `bytes` of data blocks make; at least one.
pub fn piece_count(bytes: u64) -> usize {
    usize::try_from(bytes.div_ceil(MAX_PIECE_BYTES)).unwrap_or(usize::MAX).max(1)
}

/// `[start, end)` cut at `cuts`, keys inside it in ascending order: the spans in order, which cover it once.
pub fn spans(start: &[u8], end: &[u8], cuts: &[Vec<u8>]) -> Vec<KeySpan> {
    let mut out = Vec::with_capacity(cuts.len() + 1);
    let mut from = start.to_vec();
    for cut in cuts {
        let inside = from.as_slice() < cut.as_slice() && (end.is_empty() || cut.as_slice() < end);
        if inside {
            out.push(KeySpan {
                start: std::mem::replace(&mut from, cut.clone()),
                end: cut.clone(),
            });
        }
    }
    out.push(KeySpan { start: from, end: end.to_vec() });
    out
}

/// The pieces of `[start, end)`, a span of the range whose view is `view`: cut at the bounds of its data blocks into
/// pieces of at most [`MAX_PIECE_BYTES`] of them; one piece without a view or with fewer bytes.
pub fn pieces_of(view: Option<&RangeView>, start: &[u8], end: &[u8]) -> Vec<KeySpan> {
    let whole = || vec![KeySpan { start: start.to_vec(), end: end.to_vec() }];
    let Some(view) = view else { return whole() };
    let count = piece_count(view.bytes_over(start, end));
    if count < 2 {
        return whole();
    }
    spans(start, end, &view.cuts(start, end, count))
}

#[cfg(test)]
mod tests {
    use super::{MAX_PIECE_BYTES, piece_count, spans};
    use teseladb_io::peer::KeySpan;

    #[test]
    fn a_piece_covers_at_most_sixty_four_mebibytes_of_blocks() {
        assert_eq!(piece_count(0), 1);
        assert_eq!(piece_count(1), 1);
        assert_eq!(piece_count(MAX_PIECE_BYTES), 1);
        assert_eq!(piece_count(MAX_PIECE_BYTES + 1), 2);
        assert_eq!(piece_count(10 * MAX_PIECE_BYTES - 3), 10);
    }

    #[test]
    fn the_cuts_make_spans_that_cover_the_range_once_in_order() {
        let span = |a: &[u8], b: &[u8]| KeySpan { start: a.to_vec(), end: b.to_vec() };
        let cuts = vec![b"c".to_vec(), b"f".to_vec(), b"k".to_vec()];
        assert_eq!(
            spans(b"a", b"m", &cuts),
            vec![span(b"a", b"c"), span(b"c", b"f"), span(b"f", b"k"), span(b"k", b"m")]
        );
        // Cuts outside the span, or not above the last, are passed over.
        let cuts = vec![b"a".to_vec(), b"d".to_vec(), b"d".to_vec(), b"z".to_vec()];
        assert_eq!(spans(b"b", b"m", &cuts), vec![span(b"b", b"d"), span(b"d", b"m")]);
        // An open end takes every cut above the start.
        assert_eq!(spans(b"b", b"", &[b"q".to_vec()]), vec![span(b"b", b"q"), span(b"q", b"")]);
        assert_eq!(spans(b"b", b"m", &[]), vec![span(b"b", b"m")]);
    }
}
