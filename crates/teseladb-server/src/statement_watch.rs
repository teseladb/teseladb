//! How a statement waits for a model that answers on another thread, on another node or at a provider, and for what
//! Group 0 has of it: in stretches,
//! with a look at its session before each one. The look says that the transaction goes on, since whoever waits for one
//! that says nothing undoes it, and fails when the statement was cancelled, ran out of time or lost its transaction.

use std::cell::RefCell;
use std::fmt;
use std::time::{Duration, Instant};

use teseladb_io::engine::answer::{Receiver, RecvError, RecvTimeoutError};
use teseladb_io::engine::wait::Waiter;
use teseladb_rel_core::{SqlError, SqlResult};

/// The longest a statement waits before it looks at its session again.
pub const STRETCH: Duration = Duration::from_millis(100);

/// What a statement looks at while it waits, and the error that ended its wait.
pub struct Watch {
    look: Box<dyn Fn() -> SqlResult<()>>,
    ended: RefCell<Option<SqlError>>,
}

impl fmt::Debug for Watch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Watch").field("ended", &self.ended).finish_non_exhaustive()
    }
}

impl Watch {
    /// One that calls `look` before each stretch.
    pub fn new(look: impl Fn() -> SqlResult<()> + 'static) -> Watch {
        Watch { look: Box::new(look), ended: RefCell::new(None) }
    }

    /// Whether the statement goes on.
    fn goes_on(&self) -> bool {
        match (self.look)() {
            Ok(()) => true,
            Err(e) => {
                self.ended.replace(Some(e));
                false
            }
        }
    }

    /// Whether a wait ended with an error that nobody took yet: what the statement did next has to end too, since the
    /// look of a cancelled statement fails only once.
    #[must_use]
    pub fn has_ended(&self) -> bool {
        self.ended.borrow().is_some()
    }

    /// The error that ended a wait, once.
    pub fn take_error(&self) -> Option<SqlError> {
        self.ended.take()
    }
}

/// How a wait ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Waited<T> {
    /// What it waited for came.
    Came(T),
    /// Its time passed.
    Late,
    /// The statement does not go on: [`Watch::take_error`] says why.
    Ended,
}

/// Waits with `wait`, which waits until a time and gives `None` when it passes, until `until` (`None`: no limit).
/// Without a watch it is one wait.
fn in_stretches<T>(
    watch: Option<&Watch>,
    until: Option<Instant>,
    mut wait: impl FnMut(Option<Instant>) -> Option<T>,
) -> Waited<T> {
    let Some(watch) = watch else {
        return wait(until).map_or(Waited::Late, Waited::Came);
    };
    loop {
        if !watch.goes_on() {
            return Waited::Ended;
        }
        let stretch = Instant::now() + STRETCH;
        let end = until.map_or(stretch, |until| until.min(stretch));
        if let Some(came) = wait(Some(end)) {
            return Waited::Came(came);
        }
        if until.is_some_and(|until| Instant::now() >= until) {
            return Waited::Late;
        }
    }
}

/// Waits for a notification of `waiter`.
pub fn notified(watch: Option<&Watch>, waiter: &Waiter, until: Option<Instant>) -> Waited<()> {
    in_stretches(watch, until, |end| waiter.wait(end).then_some(()))
}

/// Waits for the next answer of `answers`, or for its last sender to go.
pub fn answered<T: Send + 'static>(
    watch: Option<&Watch>,
    answers: &Receiver<T>,
    until: Option<Instant>,
) -> Waited<Result<T, RecvError>> {
    in_stretches(watch, until, |end| {
        let Some(end) = end else { return Some(answers.recv()) };
        match answers.recv_deadline(end) {
            Ok(answer) => Some(Ok(answer)),
            Err(RecvTimeoutError::Disconnected) => Some(Err(RecvError)),
            Err(RecvTimeoutError::Timeout) => None,
        }
    })
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
pub(crate) mod tests {
    use std::cell::Cell;
    use std::rc::Rc;
    use std::sync::Arc;

    use teseladb_io::engine::answer;
    use teseladb_rel_core::states;

    use super::*;

    /// A watch that counts its looks and, after `good` of them, fails as a cancelled statement does.
    pub(crate) fn counting(good: usize) -> (Watch, Rc<Cell<usize>>) {
        let looks = Rc::new(Cell::new(0));
        let count = looks.clone();
        let watch = Watch::new(move || {
            count.set(count.get() + 1);
            if count.get() <= good {
                return Ok(());
            }
            Err(SqlError::new(states::QUERY_CANCELED, "canceling statement"))
        });
        (watch, looks)
    }

    #[test]
    fn a_long_wait_looks_at_its_session_in_each_stretch() {
        let (watch, looks) = counting(usize::MAX);
        let until = Instant::now() + STRETCH * 5 / 2;
        assert_eq!(notified(Some(&watch), &Waiter::default(), Some(until)), Waited::Late);
        assert!(Instant::now() >= until);
        assert_eq!(looks.get(), 3);
        assert!(watch.take_error().is_none());
    }

    #[test]
    fn a_wait_ends_with_the_error_of_its_session() {
        let (watch, looks) = counting(1);
        let (_tx, rx) = answer::channel::<u8>();
        assert_eq!(answered(Some(&watch), &rx, None), Waited::Ended);
        assert_eq!(looks.get(), 2);
        assert_eq!(watch.take_error().map(|e| e.code), Some(states::QUERY_CANCELED));
        assert!(watch.take_error().is_none(), "it is given once");
    }

    #[test]
    fn what_comes_between_two_stretches_is_taken() {
        let (watch, _) = counting(usize::MAX);
        let waiter = Arc::new(Waiter::default());
        let other = Arc::clone(&waiter);
        let (tx, rx) = answer::channel::<u8>();
        let late = std::thread::spawn(move || {
            std::thread::sleep(STRETCH * 3 / 2);
            other.notify();
            tx.send(7).unwrap();
        });
        assert_eq!(notified(Some(&watch), &waiter, None), Waited::Came(()));
        assert_eq!(answered(Some(&watch), &rx, None), Waited::Came(Ok(7)));
        late.join().unwrap();
        assert_eq!(answered(Some(&watch), &rx, None), Waited::Came(Err(RecvError)));
    }

    #[test]
    fn without_a_watch_it_is_one_wait() {
        let mut waits = 0;
        let until = Instant::now() + STRETCH * 3;
        let waited = in_stretches(None, Some(until), |end| {
            waits += 1;
            assert_eq!(end, Some(until));
            None::<()>
        });
        assert_eq!((waited, waits), (Waited::Late, 1));
    }
}
