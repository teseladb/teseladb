//! Range tombstones across the files of a compaction (FR-008).
//!
//! A tombstone lives in the memtable and in the level 0 file of its flush whole. When a
//! compaction writes several files into a level, each file takes the piece of every surviving
//! tombstone that falls in its span: from its first key to the first key of the next file (the
//! first file from the start of the key space, the last one to its end). So the files of a level
//! keep apart, and every key still finds the tombstones that cover it in the file that holds it.

use crate::entry::RangeTombstone;

/// The piece of `t` inside `[lo, hi)` (`None` for an open end), if any.
pub(crate) fn piece(
    t: &RangeTombstone,
    lo: Option<&[u8]>,
    hi: Option<&[u8]>,
) -> Option<RangeTombstone> {
    let start = match lo {
        Some(l) if l > t.start.as_slice() => l.to_vec(),
        _ => t.start.clone(),
    };
    let end = match hi {
        Some(h) if h < t.end.as_slice() => h.to_vec(),
        _ => t.end.clone(),
    };
    (start < end).then_some(RangeTombstone { start, end, ts: t.ts })
}

/// The pieces of `tombstones` inside `[lo, hi)`.
pub(crate) fn pieces(
    tombstones: &[RangeTombstone],
    lo: Option<&[u8]>,
    hi: Option<&[u8]>,
) -> Vec<RangeTombstone> {
    tombstones.iter().filter_map(|t| piece(t, lo, hi)).collect()
}

/// The pieces of `tombstones` outside every one of `intervals` (half open, in any order).
pub(crate) fn outside(
    tombstones: &[RangeTombstone],
    intervals: &[(Vec<u8>, Vec<u8>)],
) -> Vec<RangeTombstone> {
    let mut sorted: Vec<&(Vec<u8>, Vec<u8>)> = intervals.iter().collect();
    sorted.sort();
    let mut out = Vec::new();
    for t in tombstones {
        let mut from: &[u8] = &t.start;
        for (start, end) in &sorted {
            if start.as_slice() >= t.end.as_slice() {
                break;
            }
            if end.as_slice() <= from {
                continue;
            }
            out.extend(piece(t, Some(from), Some(start)));
            from = end;
        }
        out.extend(piece(t, Some(from), None));
    }
    out
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_keys::Hlc;

    use super::*;

    fn t(s: &str, e: &str) -> RangeTombstone {
        RangeTombstone { start: s.into(), end: e.into(), ts: Hlc { physical: 7, logical: 0 } }
    }

    #[test]
    fn pieces_cover_the_tombstone_exactly_once() {
        let whole = t("c", "p");
        let spans: [(Option<&[u8]>, Option<&[u8]>); 4] = [
            (None, Some(b"e")),
            (Some(b"e"), Some(b"k")),
            (Some(b"k"), Some(b"x")),
            (Some(b"x"), None),
        ];
        let got: Vec<Option<RangeTombstone>> =
            spans.iter().map(|(lo, hi)| piece(&whole, *lo, *hi)).collect();
        assert_eq!(got, vec![Some(t("c", "e")), Some(t("e", "k")), Some(t("k", "p")), None]);
        assert_eq!(piece(&whole, None, None), Some(whole.clone()));
        assert_eq!(pieces(&[whole.clone(), t("a", "b")], Some(b"d"), None), vec![t("d", "p")]);
    }

    #[test]
    fn the_pieces_outside_intervals_leave_out_every_key_of_them() {
        let iv = |s: &str, e: &str| (s.as_bytes().to_vec(), e.as_bytes().to_vec());
        let whole = t("c", "p");
        // Out of order, one past the tombstone, one before it, two that overlap.
        let intervals = [iv("k", "m"), iv("x", "z"), iv("a", "d"), iv("f", "h"), iv("g", "i")];
        assert_eq!(
            outside(&[whole.clone(), t("x", "y")], &intervals),
            vec![t("d", "f"), t("i", "k"), t("m", "p")]
        );
        assert_eq!(outside(std::slice::from_ref(&whole), &[]), vec![whole.clone()]);
        assert_eq!(outside(&[whole], &[iv("a", "z")]), vec![]);
    }
}
