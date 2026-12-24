//! Some rows of a table chosen at random without reading all of it, as `acquire_sample_rows` of the reference does: first
//! some of the blocks, all with the same chance, and then some of the rows they have.

use std::collections::{BTreeSet, VecDeque};

use teseladb_rel_core::SqlResult;
use teseladb_rel_store::kv::{KvCursor, KvValue, Span};
use teseladb_rel_types::random::Prng;

use crate::port::Cluster;

/// The pieces that were chosen.
pub struct Chosen {
    /// Where they are, in order.
    pub spans: VecDeque<Span>,
    /// How many there are for each one of them.
    pub each: f64,
}

/// Chooses `most` of the first `count` numbers, or all of them, each with the same chance (Floyd's algorithm).
fn some_of(count: u64, most: u64, random: &mut Prng) -> BTreeSet<u64> {
    let mut chosen = BTreeSet::new();
    for last in count.saturating_sub(most)..count {
        if !chosen.insert(random.range(0, last)) {
            chosen.insert(last);
        }
    }
    chosen
}

/// Chooses `most` pieces of a span at random.
pub fn pieces(cluster: &dyn Cluster, span: &Span, (most, seed): (usize, u64)) -> SqlResult<Chosen> {
    let whole = Chosen { spans: VecDeque::from([span.clone()]), each: 1.0 };
    let parts = cluster.pieces((&span.start, &span.end))?;
    let count: u64 = parts.iter().map(|p| p.pieces).sum();
    if count <= most as u64 {
        return Ok(whole);
    }
    // The low half of the seed is for the rows.
    let places = some_of(count, most as u64, &mut Prng::new(seed >> 32));
    let mut spans: VecDeque<Span> = VecDeque::new();
    let mut first = 0;
    for part in parts {
        let inside: Vec<u64> =
            places.range(first..first + part.pieces).map(|place| place - first).collect();
        first += part.pieces;
        if inside.is_empty() {
            continue;
        }
        for (start, end) in cluster.piece_spans(&part, &inside)? {
            match spans.back_mut() {
                Some(last) if last.end == start => last.end = end,
                _ => spans.push_back(Span { start, end }),
            }
        }
    }
    Ok(Chosen { spans, each: count as f64 / places.len() as f64 })
}

/// The rows of some spans, one after another.
pub struct Several<F> {
    /// Those left.
    pub spans: VecDeque<Span>,
    /// How to read one.
    pub open: F,
    /// The one in course.
    pub at: Option<Box<dyn KvCursor>>,
}

impl<F: FnMut(Span) -> SqlResult<Box<dyn KvCursor>>> KvCursor for Several<F> {
    fn next(&mut self) -> SqlResult<Option<(Vec<u8>, KvValue)>> {
        loop {
            if let Some(at) = &mut self.at
                && let Some(row) = at.next()?
            {
                return Ok(Some(row));
            }
            let Some(span) = self.spans.pop_front() else { return Ok(None) };
            self.at = Some((self.open)(span)?);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_piece_has_the_same_chance() {
        let mut times = [0u32; 20];
        for seed in 0..2_000 {
            let chosen = some_of(20, 5, &mut Prng::new(seed));
            assert_eq!(chosen.len(), 5);
            chosen.iter().for_each(|n| times[*n as usize] += 1);
        }
        // Five hundred are expected of each, with a deviation of about nineteen.
        assert!(times.iter().all(|n| (400..600).contains(n)), "{times:?}");
        assert_eq!(some_of(3, 5, &mut Prng::new(1)), BTreeSet::from([0, 1, 2]));
    }
}
