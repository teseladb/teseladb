//! The part of a scan that each of several sessions reads. They do not talk to each other: each works out the same cuts from
//! the first and the last key of the scan, which are the same for all as they read at the same snapshot. The keys between
//! them are taken as numbers and cut in slices of the same width, more than there are sessions, which take turns: keys that
//! crowd together leave sessions with less to do, never rows out nor twice.

use teseladb_rel_core::SqlResult;
use teseladb_rel_core::services::Direction;

use super::walk::Walk;
use crate::heap::Reader;
use crate::kv::Span;

/// The slices for each session.
const SLICES: u32 = 16;

/// The bytes of a key after some that all have, as a number.
fn number(key: &[u8], common: usize) -> u64 {
    let mut bytes = [0; 8];
    bytes.iter_mut().zip(key.iter().skip(common)).for_each(|(to, from)| *to = *from);
    u64::from_be_bytes(bytes)
}

/// The keys that cut what goes from a key to another in some slices, in order; fewer when there is no room for them all.
fn cuts(first: &[u8], last: &[u8], slices: u32) -> Vec<Vec<u8>> {
    let common = first.iter().zip(last).take_while(|(a, b)| a == b).count();
    let (from, to) = (number(first, common), number(last, common));
    let width = u128::from(to.saturating_sub(from));
    let mut cuts: Vec<Vec<u8>> = (1..slices)
        .map(|i| {
            let ahead = width * u128::from(i) / u128::from(slices);
            // It is less than the width, which is of 64 bits.
            let at = from + u64::try_from(ahead).unwrap_or_default();
            [&last[..common], &at.to_be_bytes()].concat()
        })
        .collect();
    cuts.dedup();
    cuts
}

/// What a session reads of some spans, which are in order: its slices, in order too.
fn slices(spans: &[Span], cuts: &[Vec<u8>], (mine, of): (u32, u32)) -> Vec<Span> {
    let mut out = Vec::new();
    for span in spans {
        for at in (0..=cuts.len()).filter(|at| *at as u32 % of == mine) {
            let from = at.checked_sub(1).map(|before| &cuts[before]);
            let start = from.map_or(&span.start, |cut| cut.max(&span.start));
            let end = cuts.get(at).map_or(&span.end, |cut| cut.min(&span.end));
            if start < end {
                out.push(Span { start: start.clone(), end: end.clone() });
            }
        }
    }
    out
}

/// The spans of a session of some that read some spans together: as the table was divided, when it was.
pub(super) fn of(reader: &Reader, spans: Vec<Span>, part: (u32, u32)) -> SqlResult<Vec<Span>> {
    if let Some(mine) = reader.division.as_ref().and_then(|d| d.part(&spans, part)) {
        return Ok(mine);
    }
    let end = |direction| -> SqlResult<Option<Vec<u8>>> {
        let mut walk = Walk::new(reader.kv.clone(), reader.at, spans.clone(), direction, 1);
        Ok(walk.next(direction)?.map(|(key, _)| key))
    };
    let (Some(first), Some(last)) = (end(Direction::Forward)?, end(Direction::Backward)?) else {
        return Ok(Vec::new());
    };
    let cuts = cuts(&first, &last, part.1.saturating_mul(SLICES));
    Ok(slices(&spans, &cuts, part))
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    fn span(start: &[u8], end: &[u8]) -> Span {
        Span { start: start.to_vec(), end: end.to_vec() }
    }

    #[test]
    fn each_key_is_in_the_slices_of_one_session() {
        let spans = [span(b"k", b"k\x05"), span(b"k\x05\x07", b"k\x30"), span(b"k\x80", b"l")];
        let ends = [
            (&b"k\x01"[..], &b"k\xF0\x01\x02"[..]),
            (b"k", b"k\x00"),
            (b"k\x01", b"k\x01"),
            (b"k\x01\x01\x01\x01\x01\x01\x01\x01\x01", b"k\x01\x01\x01\x01\x01\x01\x01\x03"),
        ];
        for (first, last) in ends {
            for of in [1, 2, 3, 7] {
                let cuts = cuts(first, last, of * SLICES);
                assert!(cuts.is_sorted(), "{cuts:?}");
                let parts: Vec<Vec<Span>> =
                    (0..of).map(|i| slices(&spans, &cuts, (i, of))).collect();
                assert!(parts.iter().all(|p| p.is_sorted()));
                for a in 0..=255u8 {
                    for b in [&[][..], &[0], &[7], &[255, 1]] {
                        let key = [b"k", &[a][..], b].concat();
                        let holds = |all: &[Span]| {
                            all.iter().filter(|s| s.start <= key && key < s.end).count()
                        };
                        let found: usize = parts.iter().map(|p| holds(p)).sum();
                        assert_eq!(found, holds(&spans), "{key:?} of {of}");
                    }
                }
            }
        }
    }
}
