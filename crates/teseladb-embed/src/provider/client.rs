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

use super::batch::{BatchLimits, next_batch};
use super::rerank::{parse_scores, rerank_body, rerank_path};
use super::response::{ResponseError, detail, parse_embeddings};
use super::retry::Backoff;
use super::shapes::{ApiShape, BodySpec, KeyChoice, Mode, embeddings_path, request_body};

/// The detail of an answer that did not come in time.
pub const TIMED_OUT: &str = "no answer in time";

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
    /// Its score in a rerank, as the provider wrote it.
    Score(f64),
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
    /// The node did not send the request: it does not admit the address of the endpoint, or the key does not open.
    NotSent(String),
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
    /// The query of a rerank ([`super::rerank`]); `None` for the embeddings.
    rerank: Option<String>,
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
            rerank: None,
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

    /// A job that scores `texts` against `query` ([`super::rerank`]), always with the provider's `queryKey`.
    pub(super) fn rerank(
        config: ClientConfig,
        query: String,
        texts: Vec<String>,
        deadline_ms: Option<u64>,
    ) -> Job {
        Job { rerank: Some(query), ..Job::new(config, Mode::Query, texts, deadline_ms) }
    }

    /// What to do at `now_ms`.
    pub fn step(&mut self, now_ms: u64) -> Step {
        if self.failed.is_some() {
            return Step::Done;
        }
        if let Some(f) = &self.in_flight {
            return Step::AwaitReply { deadline_ms: f.deadline_ms };
        }
        if self.all_sent() {
            return Step::Done;
        }
        if now_ms < self.wait_until {
            return Step::Wait { until_ms: self.wait_until };
        }
        let batch = match self.pending.pop_front() {
            Some(b) => b,
            None => {
                let limits = self.config.limits.with_announced(self.config.announced);
                let b = next_batch(&self.texts, self.next, limits);
                self.next = b.end;
                b
            }
        };
        let request = self.request(&batch);
        let by_timeout = now_ms.saturating_add(self.config.timeout_ms);
        let deadline_ms = self.deadline_ms.map_or(by_timeout, |d| d.min(by_timeout));
        self.in_flight = Some(InFlight { batch, deadline_ms });
        Step::Send(request)
    }

    /// Whether every text went in a batch that got its answer.
    fn all_sent(&self) -> bool {
        self.next >= self.texts.len() && self.pending.is_empty() && self.in_flight.is_none()
    }

    fn request(&self, batch: &Range<usize>) -> Request {
        let c = &self.config;
        if let Some(query) = &self.rerank {
            let texts: Vec<&str> = self.texts[batch.clone()].iter().map(String::as_str).collect();
            return Request {
                path: rerank_path(&c.base_path),
                body: rerank_body(&c.model, query, &texts),
                key: KeyChoice::Query,
                texts: batch.len(),
            };
        }
        let spec = BodySpec {
            shape: c.shape,
            model: &c.model,
            dimensions: c.dimensions,
            model_dimensions: c.model_dimensions,
            mode: self.mode,
        };
        let texts: Vec<&str> = self.texts[batch.clone()].iter().map(String::as_str).collect();
        Request {
            path: embeddings_path(&c.base_path),
            body: request_body(&spec, &texts),
            key: self.mode.key(),
            texts: batch.len(),
        }
    }

    /// The answer to the request in flight, at `now_ms`. Without a request in flight (its deadline passed), nothing.
    pub fn on_reply(&mut self, now_ms: u64, reply: &Reply<'_>) {
        let Some(InFlight { batch, .. }) = self.in_flight.take() else { return };
        let status = reply.status;
        match status {
            200..=299 => self.embedded(batch, reply.body),
            401 | 403 | 404 => {
                self.errors += 1;
                let detail = detail(status, reply.body);
                self.failed = Some(IndexError::Refused { status, detail });
            }
            300..=399 => {
                self.errors += 1;
                self.failed = Some(IndexError::Redirect { status });
            }
            429 | 500..=599 => {
                self.retry(now_ms, batch, reply.retry_after_ms, detail(status, reply.body));
            }
            400..=499 => self.split(batch, detail(status, reply.body)),
            _ => self.retry(now_ms, batch, None, detail(status, reply.body)),
        }
    }

    /// A 2xx answer to `batch`: its vectors in their places, or the answer refused whole.
    fn embedded(&mut self, batch: Range<usize>, body: &[u8]) {
        if self.rerank.is_some() {
            return self.scored(batch, body);
        }
        match parse_embeddings(body, batch.len(), self.config.dimensions) {
            Ok(e) => {
                self.backoff.reset();
                self.tokens = self.tokens.saturating_add(e.tokens);
                for (place, vector) in batch.zip(e.vectors) {
                    self.results[place] = Some(TextResult::Vector(vector));
                }
            }
            Err(e) => {
                self.errors += 1;
                self.failed = Some(IndexError::BadResponse(e));
            }
        }
    }

    /// A 2xx answer to the rerank of `batch`: each text's score in its place, or the answer refused whole.
    fn scored(&mut self, batch: Range<usize>, body: &[u8]) {
        match parse_scores(body, batch.len()) {
            Ok(s) => {
                self.backoff.reset();
                self.tokens = self.tokens.saturating_add(s.tokens);
                for (place, score) in batch.zip(s.scores) {
                    // The score stays the double the provider wrote: `$rerank` gives it as it came.
                    self.results[place] = Some(TextResult::Score(score));
                }
            }
            Err(e) => {
                self.errors += 1;
                self.failed = Some(IndexError::BadResponse(e));
            }
        }
    }

    /// Another 4xx for `batch`: its halves go first, or its one text is rejected with `why`.
    fn split(&mut self, batch: Range<usize>, why: String) {
        if batch.len() <= 1 {
            self.errors += 1;
            self.results[batch.start] = Some(TextResult::Rejected(why));
            return;
        }
        let mid = batch.start + batch.len() / 2;
        self.pending.push_front(mid..batch.end);
        self.pending.push_front(batch.start..mid);
    }

    /// `batch` failed in a way retrying can mend: it goes again after the wait, unless that passes the job's deadline.
    fn retry(&mut self, now_ms: u64, batch: Range<usize>, provider_ms: Option<u64>, why: String) {
        self.retries += 1;
        self.errors += 1;
        self.wait_until = now_ms.saturating_add(self.backoff.next_wait(provider_ms));
        if self.deadline_ms.is_some_and(|d| self.wait_until > d) {
            self.failed = Some(IndexError::Unavailable(why));
            return;
        }
        self.last_failure = why;
        self.pending.push_front(batch);
    }

    /// The answer to the request in flight did not come by its deadline: it is cut and retried.
    pub fn on_timeout(&mut self, now_ms: u64) {
        if let Some(InFlight { batch, .. }) = self.in_flight.take() {
            self.retry(now_ms, batch, None, TIMED_OUT.to_owned());
        }
    }

    /// The connection of the request in flight failed (`detail` says how): it is retried.
    pub fn on_transport_error(&mut self, now_ms: u64, detail: &str) {
        if let Some(InFlight { batch, .. }) = self.in_flight.take() {
            self.retry(now_ms, batch, None, detail.to_owned());
        }
    }

    /// An error of the whole index the server found (an address the node does not admit): the job ends with it.
    pub fn fail(&mut self, error: IndexError) {
        self.in_flight = None;
        self.failed = Some(error);
    }

    /// The detail of the last failure that was retried; empty without one.
    #[must_use]
    pub fn last_failure(&self) -> &str {
        &self.last_failure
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
        if let Some(e) = self.failed {
            return Some(Outcome::Failed(e));
        }
        if !self.all_sent() {
            return None;
        }
        let results: Option<Vec<TextResult>> = self.results.into_iter().collect();
        results.map(|results| Outcome::Embedded { results, tokens: self.tokens })
    }
}
