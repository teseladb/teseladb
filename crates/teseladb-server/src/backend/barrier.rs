//! The statement barrier of a command of several writes (005 FR-036, D-163): while the command
//! runs, each write is answered once its entry is in the leader's log and the backend keeps, for
//! each range, the last entry of each term it wrote; at the end it asks the leader of each range
//! for a barrier with them at the command's write concern. Every range is asked before any
//! answer is awaited: asked one after the other, a command that wrote in five partitions of a
//! collection made five trips to five cores in a row at its end (D-186).

use std::collections::BTreeMap;
use std::time::Instant;
use teseladb_io::engine::CoreInput;
use teseladb_io::engine::answer::{self as mpsc, Receiver};
use teseladb_io::engine::wait;

use teseladb_range::ack::{EntryId, W, WriteConcern};
use teseladb_range::host::RangeError;
use teseladb_types::GroupId;
use teseladb_wire::error::{
    CommandError, INTERNAL_ERROR, RangeContext, UNSATISFIABLE_WRITE_CONCERN, from_range,
};

use super::{RETRY_PAUSE, ServerBackend};
use crate::data::{DataReply, DataReq};
use crate::data_wire::{RemoteReply, RemoteReq};
use crate::logic::NodeMsg;
use crate::routes::Gone;

/// The entries a command wrote: for each range, the last index of each term.
#[derive(Debug, Default)]
pub(super) struct Statements {
    ranges: BTreeMap<GroupId, BTreeMap<u64, u64>>,
}

impl Statements {
    /// Keeps entry `e`, which a write of range `g` answered with.
    pub(super) fn note(&mut self, g: GroupId, e: EntryId) {
        let last = self.ranges.entry(g).or_default().entry(e.term).or_insert(e.index);
        *last = (*last).max(e.index);
    }
}

/// Why a range's barrier failed.
enum Failed {
    /// The range's error.
    Range(RangeError),
    /// An answer of another kind.
    Answer,
}

/// What the barrier of range `g`, gone from the routing table, settles from where it stands on
/// this node (`gone`): its entries hold if the replica merged away here applied each of them
/// with its term, since all it applied was committed and on every replica's disk before the
/// merge; the cause of the doubt otherwise; `None` while a core of the node still holds it, to
/// look again.
fn after_merge(gone: &Gone, entries: &[EntryId]) -> Option<Result<(), &'static str>> {
    match gone {
        Gone::Merged(kept) if entries.iter().all(|e| kept.holds(e.term, e.index)) => Some(Ok(())),
        Gone::Merged(_) => Some(Err("the range merged away without an entry")),
        Gone::Leaving => None,
        Gone::Unknown => Some(Err("the range left the routing table")),
    }
}

/// A line of the node's log saying why the barrier of range `g` over `entries` left them in
/// doubt (`EntryLost`, 11602): which of its causes fired.
fn tell_failed(cause: &str, g: GroupId, entries: &[EntryId]) {
    let entries: Vec<String> = entries.iter().map(|e| format!("{}:{}", e.term, e.index)).collect();
    crate::ranges::tell_range(
        crate::log::Level::Warn,
        "a command's barrier left its writes in doubt",
        g,
        &format!(",\"cause\":{cause:?},\"entries\":{entries:?}"),
    );
}

/// The write concern a barrier falls back to when the command's asks for more replicas than a
/// range has, as a single write does (`Writer::write`).
const MAJORITY: WriteConcern = WriteConcern { w: W::Majority, j: true };

/// The first answer to each of `asks`, every one sent with `send` before any answer is awaited,
/// in their order: `None` for one that could not be sent or had no answer by `until`.
fn ask_all<A, T: Send + 'static>(
    asks: &[A],
    send: impl FnMut(&A) -> Option<Receiver<T>>,
    until: Instant,
) -> Vec<Option<T>> {
    let sent: Vec<Option<Receiver<T>>> = asks.iter().map(send).collect();
    sent.into_iter().map(|rx| rx.and_then(|rx| rx.recv_deadline(until).ok())).collect()
}

/// Whether a barrier refused with `e` is asked again: the range has no leader that answers yet,
/// or moved.
fn asks_again(e: &RangeError) -> bool {
    matches!(
        e,
        RangeError::NotLeader { .. }
            | RangeError::Overloaded
            | RangeError::Timeout
            | RangeError::Unavailable
            | RangeError::OutOfRange
    )
}

/// What the first answer to a range's barrier settles: its confirmation or the failure that
/// ends it. `None` when the range has to be asked again, or did not answer.
fn first_answer(first: Option<Result<DataReply, RangeError>>) -> Option<Result<(), Failed>> {
    match first? {
        Ok(DataReply::Remote(RemoteReply::Settled)) => Some(Ok(())),
        Ok(_) => Some(Err(Failed::Answer)),
        Err(e) if asks_again(&e) => None,
        Err(e) => Some(Err(Failed::Range(e))),
    }
}

impl ServerBackend {
    /// Sends the barrier of range `g` to its core on this node; `None` when the range has no
    /// route or its core is gone.
    fn send_barrier(
        &self,
        g: GroupId,
        entries: &[EntryId],
        wc: WriteConcern,
    ) -> Option<Receiver<Result<DataReply, RangeError>>> {
        let route = self.h.routes.entry(g)?;
        let req = RemoteReq::Barrier { entries: entries.to_vec(), wc };
        let (tx, rx) = mpsc::channel();
        let msg = NodeMsg::Data(DataReq::Remote(g, req), tx);
        self.cores.get(usize::from(route.core))?.send(CoreInput::App(msg)).ok()?;
        Some(rx)
    }

    /// The barrier of every range in `statements` at `wc`. They are all asked at once; a range
    /// whose first answer says to ask again, or that gave none, goes on alone
    /// ([`ServerBackend::barrier`]), which asks again and waits, in the ranges' order.
    pub(super) fn barriers(
        &mut self,
        statements: Statements,
        wc: WriteConcern,
    ) -> Result<(), CommandError> {
        let asks: Vec<(GroupId, Vec<EntryId>)> = statements
            .ranges
            .into_iter()
            .map(|(g, terms)| {
                (g, terms.into_iter().map(|(term, index)| EntryId { term, index }).collect())
            })
            .collect();
        let until = self.until();
        let first = ask_all(&asks, |(g, entries)| self.send_barrier(*g, entries, wc), until);
        let mut unsatisfiable = false;
        for ((g, entries), first) in asks.into_iter().zip(first) {
            let settled = match first_answer(first) {
                Some(Err(Failed::Range(RangeError::EntryLost))) => {
                    tell_failed("the range's leader does not hold an entry", g, &entries);
                    Err(Failed::Range(RangeError::EntryLost))
                }
                Some(settled) => settled,
                None => self.barrier(g, &entries, wc),
            };
            match settled {
                Err(Failed::Range(RangeError::Unsatisfiable)) => {
                    unsatisfiable = true;
                    self.barrier(g, &entries, MAJORITY).map_err(|e| self.barrier_error(e))?;
                }
                r => r.map_err(|e| self.barrier_error(e))?,
            }
        }
        match unsatisfiable {
            true => Err(CommandError::new(UNSATISFIABLE_WRITE_CONCERN, "unsatisfiable")),
            false => Ok(()),
        }
    }

    /// The barrier of range `g`: through the core of the range on this node, to its leader,
    /// asked again while the range has no leader that answers, until the command's deadline. A
    /// range that is gone (merged into another) took its log with it: its entries are in doubt.
    fn barrier(&mut self, g: GroupId, entries: &[EntryId], wc: WriteConcern) -> Result<(), Failed> {
        let until = self.until();
        loop {
            let Some(route) = self.h.routes.entry(g) else {
                match after_merge(&self.h.routes.gone(g), entries) {
                    Some(Ok(())) => return Ok(()),
                    Some(Err(cause)) => {
                        tell_failed(cause, g, entries);
                        return Err(Failed::Range(RangeError::EntryLost));
                    }
                    None if Instant::now() >= until => {
                        tell_failed("the range left the routing table", g, entries);
                        return Err(Failed::Range(RangeError::EntryLost));
                    }
                    None => {
                        wait::sleep(RETRY_PAUSE);
                        continue;
                    }
                }
            };
            let req = RemoteReq::Barrier { entries: entries.to_vec(), wc };
            let core = usize::from(route.core);
            let e = match self.ask(core, |tx| NodeMsg::Data(DataReq::Remote(g, req), tx), until) {
                Some(Ok(DataReply::Remote(RemoteReply::Settled))) => return Ok(()),
                Some(Ok(_)) => return Err(Failed::Answer),
                Some(Err(e)) => e,
                None => RangeError::Timeout,
            };
            if !asks_again(&e) || Instant::now() >= until {
                // Past the deadline a range that did not answer leaves its entries in doubt.
                let e = match e {
                    RangeError::OutOfRange => {
                        tell_failed("no replica of the range answered by the deadline", g, entries);
                        RangeError::EntryLost
                    }
                    RangeError::EntryLost => {
                        tell_failed("the range's leader does not hold an entry", g, entries);
                        RangeError::EntryLost
                    }
                    e => e,
                };
                return Err(Failed::Range(e));
            }
            wait::sleep(RETRY_PAUSE);
        }
    }

    fn barrier_error(&self, e: Failed) -> CommandError {
        let max_time_expired = self.max_until.is_some_and(|m| Instant::now() >= m);
        match e {
            Failed::Answer => {
                CommandError::new(INTERNAL_ERROR, "a barrier answered with no confirmation")
            }
            Failed::Range(e) => {
                from_range(&e, RangeContext { retryable_write: false, max_time_expired })
            }
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::time::Duration;

    /// 005 FR-036: the barriers of a command go to their ranges all at once. The first range
    /// answers only once the last one was asked, so a command that waited for each answer
    /// before it asked the next range would get none from the first by its deadline.
    #[test]
    fn every_range_is_asked_for_its_barrier_before_any_answer_is_awaited() {
        let waiting: RefCell<Vec<mpsc::Sender<u32>>> = RefCell::new(Vec::new());
        let send = |range: &u32| {
            let (tx, rx) = mpsc::channel();
            waiting.borrow_mut().push(tx);
            // The last range asked: every range answers now.
            if *range == 2 {
                for (at, tx) in waiting.borrow_mut().drain(..).enumerate() {
                    tx.send(10 + u32::try_from(at).expect("three ranges")).ok()?;
                }
            }
            Some(rx)
        };
        let until = Instant::now() + Duration::from_millis(200);
        assert_eq!(ask_all(&[0, 1, 2], send, until), [Some(10), Some(11), Some(12)]);
    }

    /// A first answer that refuses for good ends the barrier as it did when it was asked alone;
    /// one from a range without a leader that answers leaves it to be asked again.
    #[test]
    fn the_first_answer_settles_the_barrier_or_leaves_it_to_be_asked_again() {
        let settled = Some(Ok(DataReply::Remote(RemoteReply::Settled)));
        assert!(matches!(first_answer(settled), Some(Ok(()))));
        let lost = first_answer(Some(Err(RangeError::EntryLost)));
        assert!(matches!(lost, Some(Err(Failed::Range(RangeError::EntryLost)))));
        let above = first_answer(Some(Err(RangeError::Unsatisfiable)));
        assert!(matches!(above, Some(Err(Failed::Range(RangeError::Unsatisfiable)))));
        let other = first_answer(Some(Ok(DataReply::Remote(RemoteReply::Rows(Vec::new())))));
        assert!(matches!(other, Some(Err(Failed::Answer))));
        for again in [RangeError::Overloaded, RangeError::Timeout, RangeError::OutOfRange] {
            assert!(first_answer(Some(Err(again))).is_none());
        }
        assert!(first_answer(None).is_none());
    }

    /// 005 FR-036: a range merged into another while a command wrote in it took its log with it,
    /// and the command's barrier failed with 11602 (the drivers' bulk writes with an
    /// `updateMany`). What its replica here applied, with its terms, settles the barrier.
    #[test]
    fn a_barrier_of_a_range_merged_away_holds_the_entries_its_replica_applied() {
        use crate::hosting::MergedAway;
        let at = |term, index| EntryId { term, index };
        // Terms 1 for 1..=4, 3 from 5; applied up to 9.
        let kept = Gone::Merged(MergedAway { applied: 9, runs: vec![(1, 1), (5, 3)] });
        assert_eq!(after_merge(&kept, &[at(1, 4), at(3, 9)]), Some(Ok(())));
        // Past what it applied, or of another term at its index: in doubt.
        assert!(matches!(after_merge(&kept, &[at(3, 10)]), Some(Err(_))));
        assert!(matches!(after_merge(&kept, &[at(1, 4), at(2, 5)]), Some(Err(_))));
        // Its replica here still going: asked again. None here: in doubt.
        assert_eq!(after_merge(&Gone::Leaving, &[at(1, 1)]), None);
        assert!(matches!(after_merge(&Gone::Unknown, &[at(1, 1)]), Some(Err(_))));
    }

    #[test]
    fn a_barrier_that_cannot_be_sent_or_has_no_answer_gives_none() {
        let kept = RefCell::new(Vec::new());
        let send = |range: &u32| match range {
            0 => None,
            1 => {
                let (tx, rx) = mpsc::channel::<u32>();
                kept.borrow_mut().push(tx);
                Some(rx)
            }
            _ => {
                let (tx, rx) = mpsc::channel();
                tx.send(7).ok()?;
                Some(rx)
            }
        };
        let until = Instant::now() + Duration::from_millis(20);
        assert_eq!(ask_all(&[0, 1, 2], send, until), [None, None, Some(7)]);
    }
}
