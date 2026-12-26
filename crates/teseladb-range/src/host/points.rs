//! The rows of some keys of a range, read as one request at one mark (032 FR-008): it is confirmed and counted once, and
//! what is not in memory is asked of the disk at the same time for all of them.

use std::cell::RefCell;

use teseladb_hlc::Hlc;
use teseladb_lsm::Lsm;

use super::{RangeError, Reply, read_fault};
use crate::latch::{Latches, ReadWait};
use crate::push::{Met, Piece, ReadFault, TxnView, Window, read_visible};
use crate::read::{ReadConcern, admit_read};
use crate::tscache::TsCache;

fn after(key: &[u8]) -> Vec<u8> {
    [key, &[0]].concat()
}

/// Whether some keys, each after the one before, are all in `[start, end)`.
pub(super) fn are_inside(keys: &[Vec<u8>], (start, end): (&[u8], &[u8])) -> bool {
    keys.is_sorted_by(|a, b| a < b)
        && keys.first().is_some_and(|k| start <= k.as_slice())
        && keys.last().is_some_and(|k| k.as_slice() < end)
}

/// [`admit_read`] for each of the keys, and not for those between them, which nobody reads.
pub(super) fn admit(
    latches: &Latches,
    cache: &mut TsCache,
    keys: &[Vec<u8>],
    ts: Hlc,
    concern: ReadConcern,
) -> ReadWait {
    let mut waits = keys.iter().map(|k| admit_read(latches, cache, k, &after(k), ts, concern));
    waits.find(|wait| *wait != ReadWait::Free).unwrap_or(ReadWait::Free)
}

/// The keys of a read while it goes on.
pub(super) struct Points {
    at: Hlc,
    uncertain_to: Option<Hlc>,
    /// The windows above the mark not looked at yet, and the newest version of another writer in the others.
    windows: Vec<Window>,
    newest: Option<Hlc>,
    /// The keys not read yet, by their place.
    left: Vec<usize>,
    found: Vec<Option<(u8, Vec<u8>)>>,
}

/// Goes through what is left once: `step` says whether it is still left. The first fault ends it, but for the intents
/// of others, whose owners go together.
fn go_through<T>(
    left: &mut Vec<T>,
    mut step: impl FnMut(&mut T) -> Option<Result<(), ReadFault>>,
) -> Result<(), ReadFault> {
    let (mut fault, mut met) = (None, Met::default());
    left.retain_mut(|one| match step(one) {
        _ if fault.is_some() => true,
        None => true,
        Some(Ok(())) => false,
        Some(Err(ReadFault::Intents(owners))) => {
            met.add(owners, 0);
            true
        }
        Some(Err(e)) => {
            fault = Some(e);
            true
        }
    });
    fault.or_else(|| met.take()).map_or(Ok(()), Err)
}

impl Points {
    pub(super) fn new(
        lsm: &RefCell<Lsm>,
        keys: &[Vec<u8>],
        (at, uncertain_to): (Hlc, Option<Hlc>),
        view: &TxnView,
    ) -> Points {
        let limit = uncertain_to.filter(|limit| *limit > at);
        let window = |limit: Hlc| {
            keys.iter().map(move |k| Window::new(lsm, (k, &after(k)), (at, limit), view.own))
        };
        Points {
            at,
            uncertain_to,
            windows: limit.into_iter().flat_map(window).collect(),
            newest: None,
            left: (0..keys.len()).collect(),
            found: vec![None; keys.len()],
        }
    }

    /// The rows that are there, once every key is read; `None` while a block is being read.
    pub(super) fn step(
        &mut self,
        lsm: &RefCell<Lsm>,
        keys: &[Vec<u8>],
        view: &TxnView,
    ) -> Option<Result<Reply, RangeError>> {
        let Points { at, uncertain_to, windows, newest, left, found } = self;
        let looked = go_through(windows, |window| {
            window.step(lsm).map(|r| r.map(|version| *newest = (*newest).max(version)))
        });
        if let Err(e) = looked {
            return Some(Err(read_fault(e, *at)));
        }
        if !windows.is_empty() {
            return None;
        }
        if let Some(ts) = *newest {
            return Some(Err(RangeError::ReadUncertain { ts }));
        }
        let read = go_through(left, |n| {
            let read = read_visible(lsm, &keys[*n], (*at, *uncertain_to), view)?;
            Some(read.map(|value| found[*n] = value))
        });
        if let Err(e) = read {
            return Some(Err(read_fault(e, *at)));
        }
        if !left.is_empty() {
            return None;
        }
        let rows = keys.iter().cloned().zip(found.drain(..));
        let rows = rows.filter_map(|(key, value)| Some(Piece::Row((key, value?))));
        Some(Ok(Reply::Pieces(rows.collect())))
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    const AT: Hlc = Hlc { physical: 9, logical: 0 };

    fn keys(keys: &[&[u8]]) -> Vec<Vec<u8>> {
        keys.iter().map(|k| k.to_vec()).collect()
    }

    #[test]
    fn only_the_keys_read_are_noted_and_waited_for() {
        let (mut latches, read) = (Latches::default(), keys(&[b"a", b"c"]));
        let mut cache = TsCache::new(Hlc::default(), 100);
        let between = latches.acquire(&keys(&[b"b"])).unwrap();
        let mut admitted =
            |latches: &Latches| admit(latches, &mut cache, &read, AT, ReadConcern::Local);
        assert_eq!(admitted(&latches), ReadWait::Free, "{between:?} is not of a key read");
        latches.acquire(&keys(&[b"c"])).unwrap();
        assert_ne!(admitted(&latches), ReadWait::Free);
        let floors = [b"a", b"b", b"c"].map(|k| cache.floor_of(&[k.to_vec()]));
        assert_eq!(floors, [AT, Hlc::default(), AT]);
    }

    #[test]
    fn keys_go_up_and_are_of_the_interval() {
        let inside = |read: &[&[u8]]| are_inside(&keys(read), (b"b", b"d"));
        assert!(inside(&[b"b"]) && inside(&[b"b", b"c"]));
        let bad: [&[&[u8]]; 5] = [&[], &[b"a", b"c"], &[b"b", b"d"], &[b"c", b"b"], &[b"b", b"b"]];
        for bad in bad {
            assert!(!inside(bad), "{bad:?}");
        }
    }
}
