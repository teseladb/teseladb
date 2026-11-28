//! The queue of the pieces of the folds (012 FR-039): the pieces of every aggregation wait in
//! one queue of the node, and each reactor has at most one puller that takes them from it in
//! the order they came. A piece belongs to no reactor, so it is folded by the first one whose
//! scheduling group of the folds gets the CPU.
//!
//! Handed to one reactor each, an aggregation waited for the piece that fell behind the busiest
//! one: it ends with the last of its fourteen pieces, so its median was the 93rd percentile of
//! its pieces and its p99 their 99.9th (002 run d20f: 2 ms, 16 ms and 131 ms for 1.26 ms of
//! CPU).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

/// The most reactors that pull pieces: a node with more wakes the first ones.
pub(super) const MOST_REACTORS: usize = 256;

/// The pieces that wait, and which reactors pull them.
pub(super) struct Pieces<T> {
    waiting: Mutex<VecDeque<(u64, T)>>,
    /// Whether each reactor has a puller, running or on its way.
    pulling: [AtomicBool; MOST_REACTORS],
    /// The reactor the next piece looks at first.
    turn: AtomicU32,
    /// The number of the next piece.
    next: AtomicU64,
}

impl<T> Pieces<T> {
    /// No piece and no puller.
    pub(super) const fn new() -> Pieces<T> {
        Pieces {
            waiting: Mutex::new(VecDeque::new()),
            pulling: [const { AtomicBool::new(false) }; MOST_REACTORS],
            turn: AtomicU32::new(0),
            next: AtomicU64::new(0),
        }
    }

    fn waiting(&self) -> MutexGuard<'_, VecDeque<(u64, T)>> {
        // A thread that panicked with the lock held left the queue whole: a push or a pop.
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Queues `piece` and wakes one of the first `reactors` reactors that has no puller, the
    /// next in turn: `wake` starts the puller of the reactor it is given and says whether it
    /// could. With a puller on every reactor it wakes none. `Err` with the piece when no
    /// reactor pulls and none could be woken.
    pub(super) fn offer(
        &self,
        reactors: usize,
        piece: T,
        wake: impl Fn(usize) -> bool,
    ) -> Result<(), T> {
        let reactors = reactors.clamp(1, MOST_REACTORS);
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        self.waiting().push_back((id, piece));
        let from = self.turn.fetch_add(1, Ordering::Relaxed) as usize;
        for k in 0..reactors {
            let r = (from + k) % reactors;
            let free = self.pulling[r]
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok();
            if !free {
                continue;
            }
            if wake(r) {
                return Ok(());
            }
            self.pulling[r].store(false, Ordering::Release);
        }
        // A puller seen here after the piece was queued finds it: one that leaves looks at the
        // queue again once it no longer counts ([`Pieces::leave`]).
        if self.pulling[..reactors].iter().any(|p| p.load(Ordering::Acquire)) {
            return Ok(());
        }
        let mut waiting = self.waiting();
        match waiting.iter().position(|(i, _)| *i == id) {
            Some(at) => waiting.remove(at).map_or(Ok(()), |(_, piece)| Err(piece)),
            // A puller took it meanwhile.
            None => Ok(()),
        }
    }

    /// The piece that waited longest.
    pub(super) fn take(&self) -> Option<T> {
        self.waiting().pop_front().map(|(_, piece)| piece)
    }

    /// The puller of `reactor` found no piece: whether it goes. It stops counting and looks at
    /// the queue again, since a piece offered while it still counted woke nobody; if one waits
    /// and no other puller took the reactor meanwhile, it counts again and goes on (`false`).
    pub(super) fn leave(&self, reactor: usize) -> bool {
        let Some(pulling) = self.pulling.get(reactor) else { return true };
        pulling.store(false, Ordering::Release);
        let waits = !self.waiting().is_empty();
        let again = waits
            && pulling
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok();
        !again
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use super::*;

    #[test]
    fn a_piece_wakes_a_reactor_without_a_puller_and_any_puller_takes_it() {
        let pieces = Pieces::new();
        let woken = RefCell::new(Vec::new());
        let wake = |r: usize| {
            woken.borrow_mut().push(r);
            true
        };
        for piece in ['a', 'b', 'c'] {
            assert_eq!(pieces.offer(3, piece, wake), Ok(()));
        }
        // One reactor each, in turn.
        assert_eq!(*woken.borrow(), [0, 1, 2]);
        // Every reactor pulls: a fourth piece wakes none.
        assert_eq!(pieces.offer(3, 'd', wake), Ok(()));
        assert_eq!(woken.borrow().len(), 3);
        // Whoever asks takes them, in the order they came.
        let taken: Vec<Option<char>> = (0..5).map(|_| pieces.take()).collect();
        assert_eq!(taken, [Some('a'), Some('b'), Some('c'), Some('d'), None]);
        // The puller of reactor 2 goes. The next piece's turn is reactor 1, which still pulls:
        // it wakes reactor 2.
        assert!(pieces.leave(2));
        assert_eq!(pieces.offer(3, 'e', wake), Ok(()));
        assert_eq!(*woken.borrow(), [0, 1, 2, 2]);
        assert_eq!(pieces.take(), Some('e'));
    }

    #[test]
    fn a_piece_offered_while_the_last_puller_leaves_is_not_left_behind() {
        let pieces = Pieces::new();
        assert_eq!(pieces.offer(1, 1, |_| true), Ok(()));
        assert_eq!((pieces.take(), pieces.take()), (Some(1), None));
        // The puller found nothing and has not left yet: the piece that comes now wakes nobody.
        let woken = Cell::new(0);
        let wake = |_: usize| {
            woken.set(woken.get() + 1);
            true
        };
        assert_eq!(pieces.offer(1, 2, wake), Ok(()));
        assert_eq!(woken.get(), 0);
        // It looks again before it goes, and goes on.
        assert!(!pieces.leave(0));
        assert_eq!(pieces.take(), Some(2));
        // With nothing left it goes, and the next piece wakes its reactor again.
        assert!(pieces.leave(0));
        assert_eq!(pieces.offer(1, 3, wake), Ok(()));
        assert_eq!(woken.get(), 1);
    }

    #[test]
    fn a_piece_no_reactor_can_take_comes_back() {
        let pieces = Pieces::new();
        // No engine runs: no reactor can be woken.
        assert_eq!(pieces.offer(2, 7, |_| false), Err(7));
        assert_eq!(pieces.take(), None);
        // No reactor was left counted as pulling.
        let woken = Cell::new(usize::MAX);
        assert_eq!(pieces.offer(2, 8, |r| woken.replace(r) == usize::MAX), Ok(()));
        assert_eq!(woken.get(), 1);
        // A reactor past the node's counts for nothing.
        assert!(pieces.leave(MOST_REACTORS));
    }

    #[test]
    fn every_piece_offered_from_several_threads_is_taken_once() {
        const OFFERERS: u32 = 4;
        const EACH: u32 = 5000;
        static PIECES: Pieces<u32> = Pieces::new();
        let taken = Arc::new(AtomicU32::new(0));
        let sum = Arc::new(AtomicU64::new(0));
        let offerers: Vec<_> = (0..OFFERERS)
            .map(|o| {
                let (taken, sum) = (Arc::clone(&taken), Arc::clone(&sum));
                std::thread::spawn(move || {
                    for n in 0..EACH {
                        let (taken, sum) = (Arc::clone(&taken), Arc::clone(&sum));
                        // A puller as a reactor's: it takes until nothing waits, then leaves.
                        let wake = move |r: usize| {
                            let (taken, sum) = (Arc::clone(&taken), Arc::clone(&sum));
                            std::thread::spawn(move || {
                                loop {
                                    while let Some(piece) = PIECES.take() {
                                        sum.fetch_add(u64::from(piece), Ordering::Relaxed);
                                        taken.fetch_add(1, Ordering::Relaxed);
                                    }
                                    if PIECES.leave(r) {
                                        return;
                                    }
                                }
                            });
                            true
                        };
                        assert_eq!(PIECES.offer(3, o * EACH + n, wake), Ok(()));
                    }
                })
            })
            .collect();
        for o in offerers {
            o.join().unwrap();
        }
        let all = OFFERERS * EACH;
        let began = Instant::now();
        while taken.load(Ordering::Relaxed) < all && began.elapsed() < Duration::from_secs(20) {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(taken.load(Ordering::Relaxed), all, "pieces left behind");
        let want: u64 = (0..u64::from(all)).sum();
        assert_eq!(sum.load(Ordering::Relaxed), want);
    }
}
