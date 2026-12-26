//! How much an interval of a range holds (032 FR-014), without reading all of it.

use std::cell::RefCell;

use teseladb_range::host::RangeError;
use teseladb_range::intents::TxnId;
use teseladb_range::push::{Known, TxnView};
use teseladb_range::rows::Undone;
use teseladb_range::written::Tally;
use teseladb_rel_core::error::SqlResult;
use teseladb_rel_core::{HashMap, HashSet};

use crate::port::{Cluster, Held, Read};

/// How many rows of an interval are read. What there is beyond them is worked out.
pub const LOOKED: u64 = 8_000;

const PAGE: usize = 1_000;
/// The most transactions of others that a measure passes over.
const MET: usize = 100;

/// The keys an interval of one range holds and their bytes, for who knows this of the transactions: those of its first
/// `looked` rows, and of the others by how much more the interval takes in the store, which `taken` says. The tables that
/// share the range do not count, and what the transaction itself has written does. What another transaction is writing, or
/// has not taken away yet, does not: nobody is asked how that one ended for a size, and what was there before it counts.
pub fn measure(
    cluster: &dyn Cluster,
    (from, to): (&[u8], &[u8]),
    view: &TxnView,
    looked: u64,
    taken: impl Fn(&[u8], &[u8]) -> SqlResult<u64>,
) -> SqlResult<Held> {
    let mut read = Read { ts: cluster.mark()?, uncertain_to: None, view: view.clone() };
    let (mut keys, mut bytes, mut met) = (0, 0, 0);
    let held = |keys, bytes, is_cut| Held { keys, bytes, is_cut, ..Held::default() };
    let mut at = from.to_vec();
    while keys < looked {
        let (rows, next) = match cluster.scan((&at, to), &read, PAGE, false)? {
            Ok(page) => page,
            Err(RangeError::ReadIntent { owners, .. }) if met < MET => {
                met += 1;
                read.view.known.extend(owners.iter().map(|o| (o.txn, Known::Pushed)));
                continue;
            }
            Err(_) => return Ok(held(keys, bytes, true)),
        };
        keys += rows.len() as u64;
        bytes += rows.iter().map(|(k, v)| (k.len() + v.len()) as u64).sum::<u64>();
        match next {
            Some(next) => at = next,
            None => return Ok(held(keys, bytes, false)),
        }
    }
    let (some, whole) = (taken(from, &at)?, taken(from, to)?);
    if some == 0 || whole < some {
        return Ok(held(keys, bytes, false));
    }
    let more = |n: u64| (u128::from(n) * u128::from(whole) / u128::from(some)) as u64;
    Ok(held(more(keys), more(bytes), false))
}

/// The bytes of a page of the reference, which the planner counts in.
const PAGE_BYTES: u64 = 8_192;
/// The part of a size that was worked out that its writes may change before it is measured again: one in so many bytes. What
/// is beyond the rows that were read is known no better.
const WORKED_OUT: u64 = 100;
/// The most sizes a core keeps.
const KEPT: usize = 10_000;

/// What tells how much of an interval was written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Writes {
    /// What the replicas of this node wrote of it, when it has one of each of its ranges.
    Here(Tally),
    /// The bytes it takes in the stores of the nodes that lead its ranges.
    There(u64),
}

/// Who measured with what it had written itself, and what it had undone of it.
pub type Measurer = (TxnId, Undone);

/// A size, and what had been written when it was measured.
#[derive(Clone, Debug)]
struct Size {
    keys: u64,
    bytes: u64,
    writes: Writes,
    /// The transaction that measured it with what it had written itself.
    by: Option<Measurer>,
}

impl Size {
    /// Up to how many bytes it may have grown, and how many it may have lost.
    fn moved(&self, now: Writes) -> Option<(u64, u64)> {
        match (self.writes, now) {
            (Writes::Here(then), Writes::Here(now)) => {
                let since = now.since(then)?;
                let each = self.bytes.div_ceil(self.keys.max(1));
                // A row written again may be shorter than it was: those written are compared with the others.
                let shorter = (since.put.saturating_mul(each)).saturating_sub(since.bytes);
                Some((since.bytes, since.gone.saturating_mul(each).saturating_add(shorter)))
            }
            (Writes::There(then), Writes::There(now)) => {
                Some((then.abs_diff(now), then.abs_diff(now)))
            }
            _ => None,
        }
    }

    /// Whether a plan made with it is the one that a new measure would give.
    fn is_good(&self, now: Writes) -> bool {
        let Some((more, less)) = self.moved(now) else { return false };
        let pages = |bytes: u64| bytes.div_ceil(PAGE_BYTES);
        let (most, least) = (self.bytes.saturating_add(more), self.bytes.saturating_sub(less));
        let same = pages(most) == pages(least);
        same || (self.keys >= LOOKED && more.max(less) <= self.bytes / WORKED_OUT)
    }
}

/// An interval, by its ends.
type Ends = (Vec<u8>, Vec<u8>);

/// What is known of an interval: the size for everyone, and the one of the last that measured with what it had written, which
/// is of no use to the others.
#[derive(Debug, Default)]
struct Measured {
    all: Option<Size>,
    own: Option<Size>,
}

/// The sizes that the sessions of a core share, for their plans. One is measured again when what was written since may have
/// changed its pages.
#[derive(Debug, Default)]
pub struct Sizes {
    known: RefCell<HashMap<Ends, Measured>>,
    /// The intervals that a session is measuring.
    measuring: RefCell<HashSet<Ends>>,
}

/// What a session that needs a size does.
#[derive(Debug)]
pub enum Turn<'a> {
    /// It measures it. Another one does not begin while this is kept.
    Measure(Option<Measuring<'a>>),
    /// Another one is measuring it: the keys and the bytes it had.
    Known(u64, u64),
}

/// The turn of a session that measures an interval.
#[derive(Debug)]
pub struct Measuring<'a> {
    sizes: &'a Sizes,
    ends: Ends,
}

impl Drop for Measuring<'_> {
    fn drop(&mut self) {
        self.sizes.measuring.borrow_mut().remove(&self.ends);
    }
}

impl Sizes {
    /// The keys and the bytes of an interval, if they are still good for who has written `by` there, or nothing.
    #[must_use]
    pub fn get(
        &self,
        (start, end): (&[u8], &[u8]),
        by: Option<&Measurer>,
        writes: Writes,
    ) -> Option<(u64, u64)> {
        let sizes = self.known.borrow();
        let known = sizes.get(&(start.to_vec(), end.to_vec()))?;
        let own = known.own.as_ref().filter(|size| by.is_some() && size.by.as_ref() == by);
        let size = [own, known.all.as_ref()].into_iter().flatten().find(|s| s.is_good(writes))?;
        Some((size.keys, size.bytes))
    }

    /// Asks to measure an interval whose size is no longer good. While a session measures it the others go on with the one
    /// there was for everyone: with many of them writing, each one would measure it again, and find it old once it ended.
    pub fn turn(&self, (start, end): (&[u8], &[u8])) -> Turn<'_> {
        let ends = (start.to_vec(), end.to_vec());
        if self.measuring.borrow_mut().insert(ends.clone()) {
            return Turn::Measure(Some(Measuring { sizes: self, ends }));
        }
        let known = self.known.borrow();
        let all = known.get(&ends).and_then(|known| known.all.as_ref());
        all.map_or(Turn::Measure(None), |size| Turn::Known(size.keys, size.bytes))
    }

    /// Keeps what was measured. `writes` is of before.
    pub fn keep(
        &self,
        (start, end): (&[u8], &[u8]),
        by: Option<Measurer>,
        writes: Writes,
        (keys, bytes): (u64, u64),
    ) {
        let mut sizes = self.known.borrow_mut();
        if sizes.len() >= KEPT {
            sizes.clear();
        }
        let known = sizes.entry((start.to_vec(), end.to_vec())).or_default();
        let kept = if by.is_some() { &mut known.own } else { &mut known.all };
        *kept = Some(Size { keys, bytes, writes, by });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPAN: (&[u8], &[u8]) = (b"a", b"b");
    const ROW: u64 = 100;

    fn here(put: u64, bytes: u64, gone: u64) -> Writes {
        Writes::Here(Tally { epoch: 1, put, bytes, gone })
    }

    /// Whether the size of so many rows is good after some writes.
    fn holds(rows: u64, writes: Writes) -> bool {
        let sizes = Sizes::default();
        sizes.keep(SPAN, None, here(5, 500, 5), (rows, rows * ROW));
        sizes.get(SPAN, None, writes).is_some()
    }

    #[test]
    fn a_size_is_good_while_its_pages_cannot_be_others() {
        assert!(holds(10, here(5, 500, 5)));
        // Rows written again as long as they were, up to the end of the page.
        assert!(holds(10, here(5 + 70, 500 + 7_000, 5)));
        assert!(!holds(10, here(5 + 73, 500 + 7_300, 5)));
        // Shorter ones, and rows that go.
        assert!(!holds(10, here(5 + 10, 500, 5)));
        assert!(holds(10, here(5, 500, 5 + 9)));
        assert!(!holds(10, here(5, 500, 5 + 10)));
        // The first row of an empty table.
        assert!(!holds(0, here(6, 600, 5)));
    }

    #[test]
    fn a_size_that_was_worked_out_is_good_within_its_doubt() {
        let one_in_a_hundred = |rows: u64| here(5 + rows / 100, 500 + rows * ROW / 100, 5);
        assert!(holds(LOOKED, one_in_a_hundred(LOOKED)));
        assert!(!holds(LOOKED, one_in_a_hundred(LOOKED * 2)));
        assert!(!holds(LOOKED - 1, one_in_a_hundred(LOOKED - 1)));
    }

    #[test]
    fn a_size_is_not_compared_with_what_says_nothing_of_it() {
        let another = Writes::Here(Tally { epoch: 2, put: 5, bytes: 500, gone: 5 });
        assert!(!holds(10, another));
        assert!(!holds(10, Writes::There(500)));
        let sizes = Sizes::default();
        sizes.keep(SPAN, None, Writes::There(20_000), (10, 1_000));
        assert_eq!(sizes.get(SPAN, None, Writes::There(20_100)), Some((10, 1_000)));
        assert_eq!(sizes.get(SPAN, None, Writes::There(30_000)), None);
        assert_eq!(sizes.get((b"a", b"c"), None, Writes::There(20_000)), None);
    }

    #[test]
    fn what_a_transaction_wrote_counts_only_for_itself() {
        let (sizes, now) = (Sizes::default(), here(0, 0, 0));
        let (seven, eight) = (Some((TxnId(7), vec![])), Some((TxnId(8), vec![])));
        sizes.keep(SPAN, seven.clone(), now, (10, 1_000));
        assert_eq!(sizes.get(SPAN, seven.as_ref(), now), Some((10, 1_000)));
        assert_eq!(sizes.get(SPAN, eight.as_ref(), now), None);
        assert_eq!(sizes.get(SPAN, Some(&(TxnId(7), vec![(2, 4)])), now), None);
        assert_eq!(sizes.get(SPAN, None, now), None);
        sizes.keep(SPAN, None, now, (10, 1_000));
        assert!(sizes.get(SPAN, eight.as_ref(), now).is_some());
        // Nor does it take from the others the one they have.
        sizes.keep(SPAN, seven.clone(), now, (20, 2_000));
        assert_eq!(sizes.get(SPAN, None, now), Some((10, 1_000)));
        assert_eq!(sizes.get(SPAN, eight.as_ref(), now), Some((10, 1_000)));
        assert_eq!(sizes.get(SPAN, seven.as_ref(), now), Some((20, 2_000)));
    }

    #[test]
    fn a_size_is_measured_by_one_session_while_the_others_use_the_one_there_was() {
        let sizes = Sizes::default();
        // Nobody knows it yet: each one measures it.
        let first = sizes.turn(SPAN);
        assert!(matches!(&first, Turn::Measure(Some(_))), "{first:?}");
        assert!(matches!(sizes.turn(SPAN), Turn::Measure(None)));
        sizes.keep(SPAN, None, here(0, 0, 0), (10, 1_000));
        assert!(matches!(sizes.turn(SPAN), Turn::Known(10, 1_000)));
        assert!(matches!(sizes.turn((b"b", b"c")), Turn::Measure(Some(_))));
        // Once it ends, also with an error, it is the turn of another one.
        drop(first);
        assert!(matches!(sizes.turn(SPAN), Turn::Measure(Some(_))));
        assert!(matches!(sizes.turn(SPAN), Turn::Measure(Some(_))));
    }
}
