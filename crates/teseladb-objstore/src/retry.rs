//! One operation on the store as a state machine (025 FR-063): it asks to send its request,
//! takes the answer, and after a failure worth a retry asks to wait, from 100 ms doubling up to
//! 30 s, then sends again. An error of configuration ends it at once. With a deadline it gives
//! up, with an error worth a retry, when the next wait would pass it. The caller gives the time:
//! a monotonic clock in milliseconds and the wall clock in seconds for the signature.

use teseladb_http::http1::{Request, Response};

use crate::client::{Credentials, ObjError, Op, Reply, amz_date, reply, request};
use crate::url::S3Location;

/// What happened to a request's connection when no response came.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Transport {
    /// The connection closed before the whole response.
    Closed,
    /// No response within the time allowed.
    Timeout,
    /// The connection could not be opened.
    Refused,
    /// TLS failed, with why (never a credential).
    Tls(String),
}

/// The waits between attempts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Backoff {
    /// The first wait, in milliseconds.
    pub first_ms: u64,
    /// The longest wait.
    pub max_ms: u64,
}

impl Default for Backoff {
    fn default() -> Backoff {
        Backoff { first_ms: 100, max_ms: 30_000 }
    }
}

impl Backoff {
    /// The wait after failure `attempt` (from 0): the first wait doubled at each failure up to
    /// the longest, less up to a tenth of it taken from `jitter`, so that many nodes that fail
    /// together do not come back together; never below the first wait.
    #[must_use]
    pub fn wait(&self, attempt: u32, jitter: u64) -> u64 {
        let base = self.first_ms.checked_shl(attempt).filter(|w| *w <= self.max_ms && attempt < 40);
        let base = base.unwrap_or(self.max_ms);
        (base - jitter % (base / 10 + 1)).max(self.first_ms)
    }
}

/// What the call asks of its caller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// Send this request and hand the answer to [`Call::answered`].
    Send(Request),
    /// Ask again at this time of the monotonic clock.
    Wait {
        /// When, in milliseconds.
        until: u64,
    },
    /// The operation's reply.
    Done(Reply),
    /// The operation failed.
    Failed(ObjError),
}

#[derive(Clone, Debug)]
enum State {
    Ready,
    Sent,
    Waiting(u64),
    Over(Step),
}

/// One operation and its attempts.
#[derive(Clone, Debug)]
pub struct Call {
    op: Op,
    backoff: Backoff,
    deadline: Option<u64>,
    state: State,
    attempts: u32,
    failures: u32,
    jitter: u64,
}

impl Call {
    /// A call of `op` that waits as `backoff` says and gives up past `deadline`, a time of the
    /// monotonic clock, when it has one.
    #[must_use]
    pub fn new(op: Op, backoff: Backoff, deadline: Option<u64>) -> Call {
        Call { op, backoff, deadline, state: State::Ready, attempts: 0, failures: 0, jitter: 0 }
    }

    /// Its operation.
    #[must_use]
    pub fn op(&self) -> &Op {
        &self.op
    }

    /// The requests it sent.
    #[must_use]
    pub fn attempts(&self) -> u32 {
        self.attempts
    }

    /// What to do at `now` (monotonic, milliseconds), signing with `creds` at `unix_secs` (wall
    /// clock); `jitter` is a random word for the next wait.
    pub fn next(
        &mut self,
        loc: &S3Location,
        creds: &Credentials,
        now: u64,
        unix_secs: i64,
        jitter: u64,
    ) -> Step {
        self.jitter = jitter;
        match &self.state {
            State::Waiting(until) if now < *until => Step::Wait { until: *until },
            State::Ready | State::Waiting(_) => {
                self.state = State::Sent;
                self.attempts += 1;
                Step::Send(request(loc, creds, &self.op, &amz_date(unix_secs)))
            }
            State::Sent => Step::Failed(ObjError::Transient(
                "the call was asked for its next step before its answer".to_owned(),
            )),
            State::Over(step) => step.clone(),
        }
    }

    /// Takes the answer to the request sent, at `now`.
    pub fn answered(&mut self, answer: Result<Response, Transport>, now: u64) {
        if !matches!(self.state, State::Sent) {
            return;
        }
        let why = match answer.map(|r| reply(&self.op, &r)) {
            Ok(Ok(done)) => {
                self.state = State::Over(Step::Done(done));
                return;
            }
            Ok(Err(e @ ObjError::Config { .. })) => {
                self.state = State::Over(Step::Failed(e));
                return;
            }
            Ok(Err(ObjError::Transient(why))) => why,
            Err(t) => format!("{t:?}"),
        };
        let until = now + self.backoff.wait(self.failures, self.jitter);
        self.failures += 1;
        self.state = match self.deadline {
            Some(deadline) if until > deadline => State::Over(Step::Failed(ObjError::Transient(
                format!("{why}, after {} attempts", self.attempts),
            ))),
            _ => State::Waiting(until),
        };
    }
}
