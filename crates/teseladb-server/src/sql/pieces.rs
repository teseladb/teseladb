//! The pieces of a range a SQL fragment reads (025 FR-045, T102): the range's span cut at the block bounds of its
//! published view, each piece with at most [`MAX_PIECE_BYTES`] of data blocks, in key order. Each piece is a chunk of
//! its fragment's exchange, which its receiver hands on whole: the coordinator holds at most a piece of each fragment,
//! not a whole range. Without a view (the range is led elsewhere, or not published yet) the span is one piece.
//!
//! The pieces wait in the node's common queue of pieces, with those of the folds (012 FR-039,
//! `backend::queue_piece`), at most `sql_fragments::MOST_PIECES_AWAY` of a fragment at once: a fold thread takes them
//! when the node has them (012 FR-037), with batches of [`fold_thread_rows`], and otherwise the first reactor whose
//! scheduling group of the folds gets the CPU, which reads it in the SQL's group. A piece the view does not serve
//! goes to the range's core through the node's scan, as a fold's. The fragment passes on what each piece read in the
//! order of its pieces (`sql_host`).

use std::sync::atomic::{AtomicU64, Ordering};

use teseladb_io::peer::KeySpan;
use teseladb_range::view::RangeView;
use teseladb_sqlexec::operator::FOLD_BATCH_ROWS;

/// The most bytes of data blocks a piece covers (FR-045).
pub const MAX_PIECE_BYTES: u64 = 64 << 20;

/// The bytes of data blocks a piece covers at most in this process: [`MAX_PIECE_BYTES`], or what a test set with
/// [`set_piece_bytes`].
static PIECE_BYTES: AtomicU64 = AtomicU64::new(MAX_PIECE_BYTES);

/// Makes the pieces of this process cover at most `bytes` of data blocks (one at the least), for a test that cuts a
/// small range into several pieces (T101); a node keeps [`MAX_PIECE_BYTES`].
pub fn set_piece_bytes(bytes: u64) {
    PIECE_BYTES.store(bytes.max(1), Ordering::Relaxed);
}

/// The pieces of at most [`MAX_PIECE_BYTES`] that `bytes` of data blocks make; at least one.
pub fn piece_count(bytes: u64) -> usize {
    count_of(bytes, PIECE_BYTES.load(Ordering::Relaxed))
}

fn count_of(bytes: u64, most: u64) -> usize {
    usize::try_from(bytes.div_ceil(most.max(1))).unwrap_or(usize::MAX).max(1)
}

/// The rows of a batch of a piece a fold thread reads (FR-029): 8,192 when the client set no `sqlBatchRows`
/// (`client_rows`, as the fragment carries it), and the client's number, also 1,024, when it set one.
pub fn fold_thread_rows(client_rows: Option<u32>) -> usize {
    match client_rows {
        Some(rows) => usize::try_from(rows).unwrap_or(usize::MAX).max(1),
        None => FOLD_BATCH_ROWS,
    }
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
    let Some(view) = view else {
        note_cut(Cut::NoView, 1);
        return whole();
    };
    let bytes = view.bytes_over(start, end);
    note_cut(Cut::Bytes, bytes);
    if bytes == 0 {
        note_cut(Cut::NoBlocks, 1);
    }
    let count = piece_count(bytes);
    note_cut(Cut::Asked, u64::try_from(count).unwrap_or(u64::MAX));
    if count < 2 {
        note_cut(Cut::Small, 1);
        return whole();
    }
    // At most one piece per block of the file with the most blocks in the span: a span whose bytes are spread over
    // many small files is still cut (it was one piece when that file had fewer blocks than pieces asked).
    let cuts = view.cuts_at_most(start, end, count);
    if cuts.is_empty() {
        note_cut(Cut::NoCut, 1);
    }
    let pieces = spans(start, end, &cuts);
    note_cut(Cut::Made, u64::try_from(pieces.len()).unwrap_or(u64::MAX));
    pieces
}

/// What [`pieces_of`] decided, counted over this process: why a span stayed one piece, and the bytes, pieces asked
/// and pieces made of the spans it cut.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cut {
    /// A span without a published view: one piece.
    NoView,
    /// Bytes of data blocks over the spans with a view.
    Bytes,
    /// A span with a view and no data block in it (its documents in the memtable, or a span the range does not hold).
    NoBlocks,
    /// Pieces asked for by the bytes ([`piece_count`]).
    Asked,
    /// A span with fewer bytes than two pieces: one piece.
    Small,
    /// A span asked for pieces whose blocks gave no cut: one piece.
    NoCut,
    /// Pieces made.
    Made,
}

impl Cut {
    /// Every count, in the order of [`cut_counts`].
    pub const ALL: [Cut; 7] =
        [Cut::NoView, Cut::Bytes, Cut::NoBlocks, Cut::Asked, Cut::Small, Cut::NoCut, Cut::Made];
}

static CUTS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

fn note_cut(what: Cut, n: u64) {
    CUTS[what as usize].fetch_add(n, Ordering::Relaxed);
}

/// What [`pieces_of`] decided since the process started, in the order of [`Cut::ALL`].
#[must_use]
pub fn cut_counts() -> Vec<(Cut, u64)> {
    Cut::ALL.iter().map(|&c| (c, CUTS[c as usize].load(Ordering::Relaxed))).collect()
}

#[cfg(test)]
mod tests {
    use super::{MAX_PIECE_BYTES, count_of, fold_thread_rows, spans};
    use teseladb_io::peer::KeySpan;

    #[test]
    fn a_piece_covers_at_most_sixty_four_mebibytes_of_blocks() {
        let count = |bytes| count_of(bytes, MAX_PIECE_BYTES);
        assert_eq!(count(0), 1);
        assert_eq!(count(1), 1);
        assert_eq!(count(MAX_PIECE_BYTES), 1);
        assert_eq!(count(MAX_PIECE_BYTES + 1), 2);
        assert_eq!(count(10 * MAX_PIECE_BYTES - 3), 10);
        // A test's smaller pieces cut the same way; no piece covers less than a byte.
        assert_eq!(count_of(10_000, 4_096), 3);
        assert_eq!(count_of(3, 0), 3);
    }

    #[test]
    fn a_fold_thread_reads_batches_of_eight_thousand_rows_only_when_the_client_set_none() {
        assert_eq!(fold_thread_rows(None), 8192);
        // A number the client set is kept, also the reactor's own 1,024.
        assert_eq!(fold_thread_rows(Some(1024)), 1024);
        assert_eq!(fold_thread_rows(Some(500)), 500);
        assert_eq!(fold_thread_rows(Some(8192)), 8192);
        assert_eq!(fold_thread_rows(Some(0)), 1);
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

    #[test]
    fn a_span_without_a_published_view_is_one_piece() {
        let no_view = |counts: Vec<(super::Cut, u64)>| {
            counts.into_iter().find(|(c, _)| *c == super::Cut::NoView).map_or(0, |(_, n)| n)
        };
        let before = no_view(super::cut_counts());
        let pieces = super::pieces_of(None, b"a", b"m");
        assert!(no_view(super::cut_counts()) > before, "counted as a span without a view");
        assert_eq!(pieces, vec![KeySpan { start: b"a".to_vec(), end: b"m".to_vec() }]);
        let open = super::pieces_of(None, b"", b"");
        assert_eq!(open, vec![KeySpan { start: Vec::new(), end: Vec::new() }]);
    }
}
