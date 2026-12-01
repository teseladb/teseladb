//! The node's queue of statements (025 FR-038): `sqlMaxConcurrentStatements` statements at a time as coordinator,
//! one per core by default, and the others waiting in their order of arrival. The wait counts for the statement's
//! `maxTimeMS`. A statement holds its place while it computes its answer and lets it go when the answer is ready, so
//! a cursor between two `getMore` and a reply the client does not read hold none.
//!
//! The queue lives on shard 0 of the node's engine, as shard-local state that only shard 0 touches: a statement on any
//! shard posts its arrival there and parks its engine thread on the answer, and a place let go is posted back. The
//! queue is made by the first statement, so a node without SQL has none (FR-083).

use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use teseladb::engine::core::smp::Smp;
use teseladb_io::engine::answer;
use teseladb_io::engine::wait;
use teseladb_sqlexec::error::max_time_expired;
use teseladb_sqlplan::common::{Result, SqlError};
use teseladb_wire::commands::server_params::SqlParams;

use super::metrics::Gauge;

/// The shard that keeps the queue.
const QUEUE_SHARD: u32 = 0;

/// The places and the statements waiting for one, in their order of arrival.
#[derive(Debug, Default)]
pub struct Queue {
    running: usize,
    waiting: VecDeque<u64>,
}

impl Queue {
    /// A statement arrives: whether it takes a place now (with `limit` places and nobody waiting before it); if not it
    /// waits at the end of the queue.
    pub fn arrive(&mut self, ticket: u64, limit: usize) -> bool {
        if self.waiting.is_empty() && self.running < limit {
            self.running += 1;
            return true;
        }
        self.waiting.push_back(ticket);
        false
    }

    /// A statement lets its place go: the statements that take a place now, first come first.
    pub fn release(&mut self, limit: usize) -> Vec<u64> {
        self.running = self.running.saturating_sub(1);
        let mut granted = Vec::new();
        while self.running < limit {
            let Some(ticket) = self.waiting.pop_front() else { break };
            self.running += 1;
            granted.push(ticket);
        }
        granted
    }

    /// A statement stops waiting (its time ran out): whether it was still waiting. If it was not, it was given a place
    /// meanwhile and must let it go.
    pub fn leave(&mut self, ticket: u64) -> bool {
        let before = self.waiting.len();
        self.waiting.retain(|&t| t != ticket);
        self.waiting.len() != before
    }

    /// The statements with a place.
    #[must_use]
    pub fn running(&self) -> usize {
        self.running
    }

    /// The statements waiting.
    #[must_use]
    pub fn waiting(&self) -> usize {
        self.waiting.len()
    }
}

thread_local! {
    /// On [`QUEUE_SHARD`], the node's queue.
    static QUEUE: RefCell<Queue> = RefCell::new(Queue::default());
    /// On [`QUEUE_SHARD`], what tells each waiting statement that it has its place.
    static WAKE: RefCell<BTreeMap<u64, answer::Sender<()>>> = const { RefCell::new(BTreeMap::new()) };
}

/// The numbers of the statements of the process, in the order they ask.
static TICKETS: AtomicU64 = AtomicU64::new(0);

/// The places of the node: `sqlMaxConcurrentStatements`, or one for each core with 0.
#[must_use]
pub fn limit_of(params: &SqlParams) -> usize {
    match usize::try_from(params.max_concurrent_statements) {
        Ok(n) if n > 0 => n,
        _ => usize::try_from(Smp::count()).unwrap_or(1).max(1),
    }
}

/// A statement's place, let go when dropped.
#[derive(Debug)]
pub struct Permit {
    limit: usize,
    _running: Gauge,
}

impl Drop for Permit {
    fn drop(&mut self) {
        let limit = self.limit;
        post_to_queue(move || {
            let granted = QUEUE.with(|q| q.borrow_mut().release(limit));
            wake(&granted);
        });
    }
}

/// Waits, in an engine thread, for a place among `limit` until `deadline`.
///
/// # Errors
///
/// `MaxTimeMSExpired` (50) when the deadline passes first; an internal error when the engine stops.
pub fn acquire(limit: usize, deadline: Option<Instant>) -> Result<Permit> {
    let ticket = TICKETS.fetch_add(1, Ordering::Relaxed);
    let (tx, rx) = answer::channel::<()>();
    let queued = Gauge::queued();
    post_to_queue(move || {
        let now = QUEUE.with(|q| q.borrow_mut().arrive(ticket, limit));
        if now {
            // A send fails only when the statement gave up waiting: its `leave` gives the place back.
            let _ = tx.send(());
        } else {
            WAKE.with(|w| w.borrow_mut().insert(ticket, tx));
        }
    });
    let got = match deadline {
        Some(d) => rx.recv_deadline(d).map_err(|e| matches!(e, answer::RecvTimeoutError::Timeout)),
        None => rx.recv().map_err(|_| false),
    };
    drop(queued);
    match got {
        Ok(()) => Ok(Permit { limit, _running: Gauge::running() }),
        Err(true) => {
            post_to_queue(move || {
                WAKE.with(|w| w.borrow_mut().remove(&ticket));
                let still_waiting = QUEUE.with(|q| q.borrow_mut().leave(ticket));
                if !still_waiting {
                    // Its place came while it gave up: the next statement takes it.
                    let granted = QUEUE.with(|q| q.borrow_mut().release(limit));
                    wake(&granted);
                }
            });
            Err(max_time_expired("operation exceeded time limit while waiting for its turn"))
        }
        Err(false) => {
            Err(SqlError::Internal("the engine stopped while the statement waited".to_owned()))
        }
    }
}

/// The statements with a place and the ones waiting, as shard 0 sees them now.
///
/// # Errors
///
/// When the engine does not run.
pub fn state() -> std::io::Result<(usize, usize)> {
    let (tx, rx) = answer::channel::<(usize, usize)>();
    post_to_queue(move || {
        // A send fails only when the caller is gone: nobody reads the state any more.
        let _ = tx.send(QUEUE.with(|q| (q.borrow().running(), q.borrow().waiting())));
    });
    rx.recv().map_err(|_| std::io::Error::other("the engine stopped"))
}

/// Tells the statements of `tickets` that they have their place.
fn wake(tickets: &[u64]) {
    WAKE.with(|w| {
        let mut w = w.borrow_mut();
        for t in tickets {
            if let Some(tx) = w.remove(t) {
                // A send fails only when the statement gave up waiting: its `leave` gives the place back.
                let _ = tx.send(());
            }
        }
    });
}

/// Runs `f` on the queue's shard.
fn post_to_queue(f: impl FnOnce() + Send + 'static) {
    // Without an engine nothing waits for the answer either.
    let _ = wait::post(QUEUE_SHARD, Box::new(f));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statements_take_their_places_in_their_order_of_arrival() {
        let mut q = Queue::default();
        assert!(q.arrive(1, 2));
        assert!(q.arrive(2, 2));
        assert!(!q.arrive(3, 2));
        assert!(!q.arrive(4, 2));
        assert_eq!((q.running(), q.waiting()), (2, 2));
        assert_eq!(q.release(2), vec![3]);
        assert_eq!(q.release(2), vec![4]);
        assert_eq!(q.release(2), Vec::<u64>::new());
        assert_eq!((q.running(), q.waiting()), (1, 0));
    }

    #[test]
    fn a_statement_that_arrives_waits_behind_those_already_waiting() {
        let mut q = Queue::default();
        assert!(q.arrive(1, 1));
        assert!(!q.arrive(2, 1));
        // A place freed by a larger limit still goes to the first in the queue, never to a newcomer.
        assert!(!q.arrive(3, 3));
        assert_eq!(q.release(3), vec![2, 3]);
    }

    #[test]
    fn a_statement_that_gives_up_leaves_the_queue_and_one_given_a_place_says_so() {
        let mut q = Queue::default();
        assert!(q.arrive(1, 1));
        assert!(!q.arrive(2, 1));
        assert!(!q.arrive(3, 1));
        assert!(q.leave(2), "it was waiting");
        assert_eq!(q.release(1), vec![3]);
        assert!(!q.leave(3), "it had its place");
    }

    #[test]
    fn a_release_on_an_empty_queue_never_counts_below_zero() {
        let mut q = Queue::default();
        assert_eq!(q.release(1), Vec::<u64>::new());
        assert_eq!((q.running(), q.waiting()), (0, 0));
        assert!(q.arrive(1, 1), "the place is free");
    }

    #[test]
    fn a_lower_limit_grants_nobody_until_the_running_fall_under_it() {
        let mut q = Queue::default();
        assert!(q.arrive(1, 3));
        assert!(q.arrive(2, 3));
        assert!(q.arrive(3, 3));
        assert!(!q.arrive(4, 3));
        // `sqlMaxConcurrentStatements` lowered to 1 while three run.
        assert_eq!(q.release(1), Vec::<u64>::new());
        assert_eq!(q.release(1), Vec::<u64>::new());
        assert_eq!(q.release(1), vec![4]);
    }

    #[test]
    fn a_statement_not_in_the_queue_does_not_leave_it() {
        let mut q = Queue::default();
        assert!(!q.leave(9));
        assert_eq!(q.waiting(), 0);
    }

    #[test]
    fn the_places_are_the_parameter_s_when_positive_else_at_least_one() {
        let set = SqlParams { max_concurrent_statements: 5, ..SqlParams::default() };
        assert_eq!(limit_of(&set), 5);
        let unset = SqlParams { max_concurrent_statements: 0, ..SqlParams::default() };
        assert!(limit_of(&unset) >= 1, "one per core, never none");
        let negative = SqlParams { max_concurrent_statements: -3, ..SqlParams::default() };
        assert_eq!(limit_of(&negative), limit_of(&unset), "a negative value is unset");
    }
}
