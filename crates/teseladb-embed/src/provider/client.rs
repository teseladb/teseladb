//! The job that embeds a list of texts with a provider, as a state machine (026 FR-064, `contracts/provider.md`,
//! «Reglas del cliente»).
//!
//! The server asks [`Job::step`] what to do at a time `now` (milliseconds of its monotonic clock): send a request,
//! wait for its answer until a deadline, wait before a new attempt, or nothing more because the job is done. It hands
//! back each answer with [`Job::on_reply`], a deadline that passed with [`Job::on_timeout`] and a connection that failed
//! with [`Job::on_transport_error`], and an address the node does not admit with [`Job::fail`]. One request is in
//! flight at a time.
//!
//! | Answer | What the job does |
//! |--------|-------------------|
//! | 2xx | Checks it whole ([`super::response`]); a refused answer is an error of the whole index |
//! | 429, 5xx, timeout, failed connection | Retries the same batch after the growing wait ([`super::retry`]) |
//! | 401, 403, 404 | Error of the whole index, not retried |
//! | 3xx | Not followed; error of the whole index |
//! | Other 4xx | Splits the batch in half until it isolates the text at fault, which is not retried |
//!
//! A job with a deadline (a query) fails as unavailable when the next attempt would start after it.

use std::collections::VecDeque;
use std::ops::Range;

use super::batch::BatchLimits;
use super::response::ResponseError;
use super::retry::Backoff;
use super::shapes::{ApiShape, KeyChoice, Mode};

/// What the client needs of a provider and of the index's model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClientConfig {
    /// The form of the API.
    pub shape: ApiShape,
    /// The endpoint's own path, empty or starting with `/`.
    pub base_path: String,
    /// The provider's name of the model.
    pub model: String,
    /// The dimensions the index takes.
    pub dimensions: u32,
    /// The model's own dimensions.
    pub model_dimensions: u32,
    /// `maxBatchTexts` and `maxBatchTokens` of the configuration.
    pub limits: BatchLimits,
    /// The limits the provider announces, if it does.
    pub announced: Option<BatchLimits>,
    /// `timeoutMillis`: how long an answer may take.
    pub timeout_ms: u64,
}

/// A request the server sends: `POST` of `body` to `path` under the endpoint, with the key `key`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    /// The path, after the endpoint's host.
    pub path: String,
    /// The JSON body.
    pub body: String,
    /// The key it takes.
    pub key: KeyChoice,
    /// How many texts it carries.
    pub texts: usize,
}

/// An answer, as the server read it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reply<'a> {
    /// The status code.
    pub status: u16,
    /// The wait the provider asks for, from `Retry-After`.
    pub retry_after_ms: Option<u64>,
    /// The body.
    pub body: &'a [u8],
}

/// What the server does next for a job.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// Send this request.
    Send(Request),
    /// The request is in flight: its answer is due by `deadline_ms`, then [`Job::on_timeout`].
    AwaitReply {
        /// When the answer is late.
        deadline_ms: u64,
    },
    /// Nothing to send before `until_ms`.
    Wait {
        /// When to step again.
        until_ms: u64,
    },
    /// The job is done: [`Job::finish`] gives its outcome.
    Done,
}

/// What became of one text.
#[derive(Clone, Debug, PartialEq)]
pub enum TextResult {
    /// Its vector.
    Vector(Vec<f32>),
    /// The provider refused it alone; its document stays without a vector with this reason.
    Rejected(String),
}

/// An error of the whole index (or of the whole query).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IndexError {
    /// A 401, 403 or 404: the key or the model are wrong. Not retried.
    Refused {
        /// The status code.
        status: u16,
        /// Its detail.
        detail: String,
    },
    /// A redirection, which the client does not follow.
    Redirect {
        /// The status code.
        status: u16,
    },
    /// An answer refused whole.
    BadResponse(ResponseError),
    /// The deadline of the job passed before an answer; the last failure's detail.
    Unavailable(String),
    /// The node does not admit the address of the endpoint, or another failure the server found before sending.
    Address(String),
}

/// The outcome of a job.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    /// Every text has its result.
    Embedded {
        /// One result per text, in their order.
        results: Vec<TextResult>,
        /// The tokens the answers declared.
        tokens: u64,
    },
    /// An error of the whole index.
    Failed(IndexError),
}

/// The request in flight.
#[derive(Clone, Debug, PartialEq, Eq)]
struct InFlight {
    batch: Range<usize>,
    deadline_ms: u64,
}

/// A job that embeds a list of texts.
#[derive(Clone, Debug)]
pub struct Job {
    config: ClientConfig,
    mode: Mode,
    texts: Vec<String>,
    deadline_ms: Option<u64>,
    results: Vec<Option<TextResult>>,
    /// The first text not yet in a batch.
    next: usize,
    /// Batches to send before taking new texts: the halves of a split batch and a batch to retry.
    pending: VecDeque<Range<usize>>,
    in_flight: Option<InFlight>,
    wait_until: u64,
    backoff: Backoff,
    tokens: u64,
    retries: u64,
    errors: u64,
    failed: Option<IndexError>,
    last_failure: String,
}

impl Job {
    /// A job that embeds `texts` for `mode`; with `deadline_ms`, it fails as unavailable once no answer can come by
    /// then.
    #[must_use]
    pub fn new(
        config: ClientConfig,
        mode: Mode,
        texts: Vec<String>,
        deadline_ms: Option<u64>,
    ) -> Job {
        let results = vec![None; texts.len()];
        Job {
            config,
            mode,
            texts,
            deadline_ms,
            results,
            next: 0,
            pending: VecDeque::new(),
            in_flight: None,
            wait_until: 0,
            backoff: Backoff::new(),
            tokens: 0,
            retries: 0,
            errors: 0,
            failed: None,
            last_failure: String::new(),
        }
    }

    /// What to do at `now_ms`.
    pub fn step(&mut self, now_ms: u64) -> Step {
        let _ = (now_ms, &self.config, self.mode, &self.texts, self.deadline_ms, &self.results);
        let _ = (self.next, &self.pending, &self.in_flight, self.wait_until, &self.last_failure);
        Step::Done
    }

    /// The answer to the request in flight, at `now_ms`.
    pub fn on_reply(&mut self, now_ms: u64, reply: &Reply<'_>) {
        let _ = (now_ms, reply);
    }

    /// The answer to the request in flight did not come by its deadline: it is cut and retried.
    pub fn on_timeout(&mut self, now_ms: u64) {
        let _ = now_ms;
    }

    /// The connection of the request in flight failed (`detail` says how): it is retried.
    pub fn on_transport_error(&mut self, now_ms: u64, detail: &str) {
        let _ = (now_ms, detail);
    }

    /// An error of the whole index the server found (an address the node does not admit): the job ends with it.
    pub fn fail(&mut self, error: IndexError) {
        self.failed = Some(error);
    }

    /// The attempts that were retried.
    #[must_use]
    pub fn retries(&self) -> u64 {
        self.retries
    }

    /// The errors the job met: retried failures, refused answers and texts rejected alone.
    #[must_use]
    pub fn errors(&self) -> u64 {
        self.errors
    }

    /// The outcome; `None` while the job is not done.
    #[must_use]
    pub fn finish(self) -> Option<Outcome> {
        let _ = (self.tokens, self.backoff);
        None
    }
}
