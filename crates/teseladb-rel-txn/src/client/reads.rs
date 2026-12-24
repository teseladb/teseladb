//! What was read at a mark (033 FR-003): the intervals to look at again to know whether anything changed since.

use teseladb_range::rows::Span;

/// With more intervals than this, neighbours are joined: what lies between them counts as read, and none is lost.
pub const MOST: usize = 1_000;

/// The intervals read, joined where they touch once they are put in order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reads {
    spans: Vec<Span>,
    /// How many of them are in order and apart.
    sorted: usize,
}

impl Reads {
    /// Adds a key.
    pub fn key(&mut self, key: &[u8]) {
        self.span(key.to_vec(), [key, &[0]].concat());
    }

    /// Adds an interval.
    pub fn span(&mut self, start: Vec<u8>, end: Vec<u8>) {
        if start >= end {
            return;
        }
        if self.spans.last().is_some_and(|(s, e)| *s <= start && end <= *e) {
            return;
        }
        self.spans.push((start, end));
        if self.spans.len() >= MOST * 2 {
            self.order();
        }
    }

    /// Whether a key was read.
    pub fn has(&self, key: &[u8]) -> bool {
        self.spans.iter().any(|(start, end)| start.as_slice() <= key && key < end.as_slice())
    }

    /// The intervals, in order and apart, [`MOST`] at most.
    pub fn intervals(&mut self) -> &[Span] {
        self.order();
        &self.spans
    }

    fn order(&mut self) {
        if self.sorted == self.spans.len() && self.sorted <= MOST {
            return;
        }
        self.spans.sort_unstable();
        self.spans = join(std::mem::take(&mut self.spans), |last, next| next.0 <= last.1);
        while self.spans.len() > MOST {
            let mut pair = false;
            self.spans = join(std::mem::take(&mut self.spans), |_, _| {
                pair = !pair;
                pair
            });
        }
        self.sorted = self.spans.len();
    }
}

/// Joins each interval to the one before when `with` says so.
fn join(spans: Vec<Span>, mut with: impl FnMut(&Span, &Span) -> bool) -> Vec<Span> {
    let mut out: Vec<Span> = Vec::with_capacity(spans.len());
    for span in spans {
        match out.last_mut() {
            Some(last) if with(last, &span) => {
                if span.1 > last.1 {
                    last.1 = span.1;
                }
            }
            _ => out.push(span),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(a: u32, b: u32) -> Span {
        (a.to_be_bytes().to_vec(), b.to_be_bytes().to_vec())
    }

    #[test]
    fn intervals_that_touch_are_one() {
        let mut r = Reads::default();
        for (a, b) in [(5, 9), (1, 3), (3, 4), (6, 7), (8, 8)] {
            let (start, end) = span(a, b);
            r.span(start, end);
        }
        assert_eq!(r.intervals(), [span(1, 4), span(5, 9)]);
        assert!(r.has(&3u32.to_be_bytes()) && !r.has(&4u32.to_be_bytes()));
        r.key(b"\xffk");
        assert_eq!(r.intervals().last(), Some(&(b"\xffk".to_vec(), b"\xffk\0".to_vec())));
    }

    #[test]
    fn many_intervals_are_joined_and_none_is_lost() {
        let mut r = Reads::default();
        let all: Vec<Span> =
            (0..5_000).map(|i| span(i * 7 % 5_000 * 10, i * 7 % 5_000 * 10 + 3)).collect();
        all.iter().for_each(|(a, b)| r.span(a.clone(), b.clone()));
        let joined = r.intervals();
        assert!(joined.len() <= MOST && joined.windows(2).all(|w| w[0].1 < w[1].0));
        let inside = |s: &Span| joined.iter().any(|j| j.0 <= s.0 && s.1 <= j.1);
        assert!(all.iter().all(inside));
    }
}
