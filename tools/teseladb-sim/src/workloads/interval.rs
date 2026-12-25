//! A client's read of the changes of an interval, range by range in key order (014 FR-004, FR-005,
//! FR-010): each read stops at the end of the range the table names for its first key, so a split
//! or a merge between two reads changes only where the next one stops, and no key is read twice or
//! skipped. The rows go up to the lowest resolved mark of the ranges: above it a range may still
//! give a version below another range's.

use teseladb_hlc::Hlc;
use teseladb_range::changes::Versioned;

/// The mark just below `ts` (the first one for the first one).
pub(crate) fn below(ts: Hlc) -> Hlc {
    match (ts.physical, ts.logical) {
        (0, 0) => ts,
        (p, 0) => Hlc { physical: p - 1, logical: u32::MAX },
        (p, l) => Hlc { physical: p, logical: l - 1 },
    }
}

/// The resolved mark of a range closed up to `closed`, with its oldest pending intent at
/// `oldest_intent`: every write at or below it is applied or will never exist, for a transaction
/// commits at its intent's mark or pushed above the closed one.
fn resolved(closed: Hlc, oldest_intent: Option<Hlc>) -> Hlc {
    oldest_intent.map_or(closed, |oldest| closed.min(below(oldest)))
}

/// A read of the changes of `[start, end)` after mark `from`.
#[derive(Clone, Debug)]
pub(crate) struct IntervalRead {
    end: Vec<u8>,
    at: Vec<u8>,
    from: Hlc,
    rows: Vec<Versioned>,
    resolved: Option<Hlc>,
}

impl IntervalRead {
    /// The read of `[start, end)` after `from`.
    pub(crate) fn new(start: &[u8], end: &[u8], from: Hlc) -> IntervalRead {
        IntervalRead {
            end: end.to_vec(),
            at: start.to_vec(),
            from,
            rows: Vec::new(),
            resolved: None,
        }
    }

    /// The first key of the next range to read (`None`: the interval is read).
    pub(crate) fn next(&self) -> Option<&[u8]> {
        (self.at < self.end).then_some(self.at.as_slice())
    }

    /// Where the read of the range that ends at `range_end` stops (empty: the end of the space).
    pub(crate) fn stop(&self, range_end: &[u8]) -> Vec<u8> {
        if range_end.is_empty() || self.end.as_slice() <= range_end {
            return self.end.clone();
        }
        range_end.to_vec()
    }

    /// The range read up to `stop` gave `rows`, closed up to `to`, with its oldest pending intent
    /// at `oldest_intent`.
    pub(crate) fn answered(
        &mut self,
        stop: Vec<u8>,
        rows: Vec<Versioned>,
        (to, oldest_intent): (Hlc, Option<Hlc>),
    ) {
        let mark = resolved(to, oldest_intent);
        self.resolved = Some(self.resolved.map_or(mark, |r| r.min(mark)));
        self.rows.extend(rows);
        self.at = stop;
    }

    /// The rows at or below the resolved mark of the read, by mark and then by key, and that mark
    /// (never below the start).
    pub(crate) fn finish(self) -> (Vec<Versioned>, Hlc) {
        let resolved = self.resolved.unwrap_or(self.from).max(self.from);
        let mut rows = self.rows;
        rows.retain(|r| r.ts <= resolved);
        rows.sort_by(|a, b| a.ts.cmp(&b.ts).then_with(|| a.key.cmp(&b.key)));
        (rows, resolved)
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    fn ts(physical: u64, logical: u32) -> Hlc {
        Hlc { physical, logical }
    }

    fn row(key: &[u8], p: u64) -> Versioned {
        Versioned { key: key.to_vec(), ts: ts(p, 0), value: None }
    }

    #[test]
    fn a_pending_intent_holds_the_resolved_mark_below_it() {
        assert_eq!(resolved(ts(100, 0), None), ts(100, 0));
        assert_eq!(resolved(ts(100, 0), Some(ts(150, 0))), ts(100, 0), "above the closed mark");
        assert_eq!(resolved(ts(100, 0), Some(ts(80, 4))), ts(80, 3));
        assert_eq!(resolved(ts(100, 0), Some(ts(80, 0))), ts(79, u32::MAX));
        assert_eq!(resolved(ts(100, 0), Some(ts(0, 0))), ts(0, 0));
    }

    #[test]
    fn a_read_stops_at_each_range_s_end_and_keeps_what_every_range_resolved() {
        let mut r = IntervalRead::new(b"b", b"m", ts(5, 0));
        assert_eq!(r.next(), Some(&b"b"[..]));
        assert_eq!(r.stop(b"f"), b"f");
        r.answered(b"f".to_vec(), vec![row(b"c", 20), row(b"d", 9)], (ts(30, 0), None));
        assert_eq!(r.next(), Some(&b"f"[..]));
        assert_eq!((r.stop(b"z"), r.stop(b"")), (b"m".to_vec(), b"m".to_vec()));
        r.answered(b"m".to_vec(), vec![row(b"g", 9)], (ts(12, 0), None));
        assert_eq!(r.next(), None);
        assert_eq!(r.finish(), (vec![row(b"d", 9), row(b"g", 9)], ts(12, 0)));
        // Ranges that resolved less than the read's start leave it there.
        let mut r = IntervalRead::new(b"b", b"m", ts(5, 0));
        r.answered(b"m".to_vec(), Vec::new(), (ts(3, 0), None));
        assert_eq!(r.finish(), (Vec::new(), ts(5, 0)));
    }
}
