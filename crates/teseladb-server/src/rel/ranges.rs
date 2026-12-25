//! What a core asks of the ranges for the sessions of the relational layer (036 FR-009): each request goes to the core of
//! this node that has the range, which sends it to its leader.

use std::cell::Cell;
use std::time::{Duration, Instant};

use teseladb_io::engine::answer::{Receiver, channel};
use teseladb_io::engine::{CoreInput, CoreSender, CoreSenders, wait};
use teseladb_range::host::{RangeError, TxnOp};
use teseladb_rel_core::{SqlError, SqlResult, states};

use crate::authz_lease::DEADLINE_SKEW;
use crate::data::{DataReply, DataReq};
use crate::data_wire::{RemoteReply, RemoteReq};
use crate::logic::NodeMsg;
use crate::node_handle::NodeHandle;

/// How long a request may take, with those that take its place.
pub(super) const DEADLINE: Duration = Duration::from_secs(30);
/// How long a request waits before it goes again to a range without a leader.
pub(super) const PAUSE: Duration = Duration::from_millis(20);
/// How long what a node asks for goes on once it stops: its sessions undo what they left in course and it keeps what it
/// counted. A cluster that has its nodes answers at once, and one that lost most of them never does.
const LEAVE: Duration = Duration::from_secs(5);
/// How often a wait looks at whether its statement goes on.
const LOOK: Duration = Duration::from_millis(50);

/// What a request says of its wait: an error ends it.
pub(super) type Check<'a> = &'a dyn Fn() -> SqlResult<()>;

type Answer = Result<RemoteReply, RangeError>;

/// The cores of the node, as one of its shards sends to them.
pub(super) struct Ranges {
    pub(super) handle: NodeHandle,
    cores: Vec<CoreSender<NodeMsg>>,
    /// Until when they are waited for, once the node stops.
    leaves: Cell<Option<Instant>>,
}

impl Ranges {
    pub(super) fn new(handle: NodeHandle) -> Ranges {
        let cores = handle.senders.iter().map(CoreSenders::sender).collect();
        Ranges { handle, cores, leaves: Cell::default() }
    }

    /// The node stops: from here on what is asked for has little time.
    pub(super) fn leave(&self) {
        self.leaves.set(Some(Instant::now() + LEAVE));
    }

    /// Whether a wait goes on, for its statement and for the node.
    fn goes_on(&self, check: Check<'_>) -> SqlResult<()> {
        check()?;
        if self.leaves.get().is_some_and(|until| Instant::now() >= until) {
            let message = "the node stopped before the cluster answered";
            return Err(SqlError::new(states::ADMIN_SHUTDOWN, message));
        }
        Ok(())
    }

    /// Waits for an answer up to a time; `None` when it did not come.
    pub(super) fn answer<T: Send + 'static>(
        &self,
        rx: &Receiver<T>,
        until: Instant,
        check: Check<'_>,
    ) -> SqlResult<Option<T>> {
        use std::sync::mpsc::RecvTimeoutError;
        loop {
            match rx.recv_deadline(until.min(Instant::now() + LOOK)) {
                Ok(value) => return Ok(Some(value)),
                Err(RecvTimeoutError::Disconnected) => return Ok(None),
                Err(RecvTimeoutError::Timeout) => self.goes_on(check)?,
            }
            if Instant::now() >= until {
                return Ok(None);
            }
        }
    }

    /// Leaves a message in the mailbox of a core; whether it took it.
    pub(super) fn tell(&self, core: usize, message: NodeMsg) -> bool {
        self.cores.get(core).is_some_and(|c| c.send(CoreInput::App(message)).is_ok())
    }

    /// The mark, in milliseconds, past which nobody has to do a request any more.
    pub(super) fn deadline(&self, until: Instant) -> u64 {
        let left = (until.saturating_duration_since(Instant::now()) + DEADLINE_SKEW).as_millis();
        let now = self.handle.clock.0.peek().physical.max(crate::clock::wall_ms());
        now.saturating_add(u64::try_from(left).unwrap_or(u64::MAX))
    }

    /// Sends a request to the range of a key; `None` when the node knows of none.
    fn send(
        &self,
        key: &[u8],
        request: &RemoteReq,
    ) -> Option<Receiver<Result<DataReply, RangeError>>> {
        let entry = self.handle.routes.lookup(key)?;
        let (tx, rx) = channel();
        let message = NodeMsg::Data(DataReq::Remote(entry.group, request.clone()), tx);
        self.tell(usize::from(entry.core), message);
        Some(rx)
    }

    /// Sends requests at once, each for the range of its key, and waits for their answers. One that finds its range without
    /// a leader goes again.
    pub(super) fn ask(
        &self,
        requests: &[(Vec<u8>, RemoteReq)],
        check: Check<'_>,
    ) -> SqlResult<Vec<Answer>> {
        let until = Instant::now() + DEADLINE;
        let mut answers: Vec<Option<Answer>> = requests.iter().map(|_| None).collect();
        loop {
            let left = answers.iter().enumerate().filter(|(_, a)| a.is_none()).map(|(n, _)| n);
            let sent: Vec<_> =
                left.map(|n| (n, self.send(&requests[n].0, &requests[n].1))).collect();
            for (n, rx) in sent {
                let came = match rx {
                    None => Err(RangeError::OutOfRange),
                    Some(rx) => match self.answer(&rx, until, check)? {
                        Some(Ok(DataReply::Remote(reply))) => Ok(reply),
                        Some(Ok(_)) => Err(RangeError::Unavailable),
                        Some(Err(e)) => Err(e),
                        None => Err(RangeError::Timeout),
                    },
                };
                let again =
                    matches!(came, Err(RangeError::NotLeader { .. } | RangeError::Overloaded));
                if !again || Instant::now() >= until {
                    answers[n] = Some(came);
                }
            }
            if answers.iter().all(Option::is_some) {
                return Ok(answers.into_iter().flatten().collect());
            }
            self.goes_on(check)?;
            wait::sleep(PAUSE);
        }
    }

    /// Sends the requests of transactions nobody waits for.
    pub(super) fn post(&self, requests: Vec<(Vec<u8>, TxnOp)>) {
        let deadline = Some(self.deadline(Instant::now() + DEADLINE));
        for (key, op) in requests {
            // Nobody has the other end of its answer.
            let _ = self.send(&key, &RemoteReq::Txn { op, deadline });
        }
    }
}
