//! The texts of a model of level 2 embedded on this node's inference threads (026 FR-082, FR-084, FR-085,
//! `contracts/encoder.md`): the bridge between the code that waits for the vectors, on a reactor's engine thread or a
//! background task, and [`crate::inference_pool`].
//!
//! [`embed`] hands one job to the queue it names, with the prepared model of the pinned file
//! ([`embed_prepare::prepared`]), and parks until the job answers or its deadline passes: the job writes its result
//! in a slot and wakes the waiter ([`Waiter`]), which reaches a parked engine thread as one message to its shard, as
//! the fold threads' answers do, so no reactor blocks and none runs the model. The job reads the tokenizer from the
//! model file ([`FileTokenizer`]) and runs the encoder within its deadline; a caller that stops waiting marks the job
//! abandoned, and a job that starts after that, or reaches a node of its graph after that, stops there.
//!
//! What comes back:
//!
//! - each text's vector, or why the encoder gave none (a value that is not a finite number, memory), which the caller
//!   treats per text (FR-069);
//! - [`InferError::Unavailable`], `EmbeddingInferenceUnavailable`, when the node runs no inference threads, the queue
//!   of queries is full, the threads stopped, or no thread served the job within its deadline;
//! - [`InferError::QueueFull`] for a job of indexing whose queue is full: its texts stay pending in their queue.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use crate::error::{
    CommandError, EMBEDDING_INFERENCE_UNAVAILABLE, EMBEDDING_MODEL_NOT_READY, INTERRUPTED,
};
use teseladb_embed::encoder::file_tokenizer::{FileTokenizer, merges_of};
use teseladb_embed::encoder::input::Role;
use teseladb_embed::encoder::job::{EmbedRequest, JobError, TextOutput};
use teseladb_infer::exec::{Budget, Cancellation, Deadline};
use teseladb_io::engine::wait::Waiter;

use crate::embed_prepare::{self, PreparedGraph};
use crate::inference_pool::{self, JobFailure, JobRun, QueueKind, Refused, Submission};
use crate::statement_watch::{Waited, Watch, notified};

/// What one job embeds.
#[derive(Clone, Debug)]
pub struct InferAsk<'a> {
    /// The queue it waits in.
    pub queue: QueueKind,
    /// The tenant whose texts they are, for the turns of the queue.
    pub tenant: u32,
    /// The model's name, for `/metrics` and the errors.
    pub model: &'a str,
    /// The SHA-256 of the pinned model file.
    pub sha256: [u8; 32],
    /// Queries or documents.
    pub role: Role,
    /// The dimensions of the vectors; `None` takes the model's.
    pub dimensions: Option<u32>,
    /// Until when the caller waits.
    pub deadline: Instant,
    /// What the statement that waits looks at meanwhile, if a statement does.
    pub watch: Option<&'a Watch>,
}

/// Why a job gave no vectors.
#[derive(Clone, Debug, PartialEq)]
pub enum InferError {
    /// `EmbeddingInferenceUnavailable`, or `EmbeddingModelNotReady` for a model this node does not hold prepared.
    Unavailable(CommandError),
    /// The queue of indexing is full: the texts stay pending.
    QueueFull,
    /// The whole job failed: dimensions the model does not have, or its budget stopped it.
    Job(String),
    /// The statement does not go on: its watch has why.
    Ended,
}

impl InferError {
    /// The error of a command: a full queue of indexing and a failed job are `EmbeddingInferenceUnavailable` there.
    #[must_use]
    pub fn into_command(self) -> CommandError {
        match self {
            InferError::Unavailable(e) => e,
            InferError::QueueFull => {
                unavailable("the queue of indexing of the inference threads is full")
            }
            InferError::Job(why) => unavailable(&why),
            InferError::Ended => CommandError::new(INTERRUPTED, "the statement was interrupted"),
        }
    }
}

fn unavailable(why: &str) -> CommandError {
    CommandError::new(EMBEDDING_INFERENCE_UNAVAILABLE, why.to_owned())
}

/// Where a job leaves its result and whom it wakes.
#[derive(Default)]
struct Slot {
    result: Mutex<Option<Result<Vec<TextOutput>, String>>>,
    waiter: Waiter,
    abandoned: AtomicBool,
}

impl Cancellation for Slot {
    fn cancelled(&self) -> bool {
        self.abandoned.load(Ordering::Acquire)
    }
}

/// A deadline on the monotonic clock.
pub(crate) struct Until(pub(crate) Instant);

impl Deadline for Until {
    fn expired(&self) -> bool {
        Instant::now() >= self.0
    }
}

/// The vectors of `texts` with the model of `ask`: from this node's inference threads when it runs them and holds the
/// model prepared, otherwise from a node tagged `workload=inference` ([`crate::embed_remote`], FR-083, FR-085), which
/// turns back to this node's threads when no such node answers.
///
/// # Errors
///
/// [`InferError`].
pub fn embed(ask: &InferAsk<'_>, texts: Vec<String>) -> Result<Vec<TextOutput>, InferError> {
    if inference_pool::node_pool().is_some() && embed_prepare::prepared(&ask.sha256).is_some() {
        return embed_here(ask, texts);
    }
    crate::embed_remote::embed_elsewhere(ask, texts)
}

/// The vectors of `texts` with the model of `ask`, from this node's inference threads.
///
/// # Errors
///
/// [`InferError`].
pub fn embed_here(ask: &InferAsk<'_>, texts: Vec<String>) -> Result<Vec<TextOutput>, InferError> {
    let Some(pool) = inference_pool::node_pool() else {
        return Err(InferError::Unavailable(unavailable(&format!(
            "embedding model {} needs inference threads, which this node does not run",
            ask.model
        ))));
    };
    let Some(prepared) = embed_prepare::prepared(&ask.sha256) else {
        return Err(InferError::Unavailable(CommandError::new(
            EMBEDDING_MODEL_NOT_READY,
            format!("embedding model {} is not prepared on this node", ask.model),
        )));
    };
    let slot = Arc::new(Slot::default());
    let job = job(prepared, Arc::clone(&slot), texts, ask.role, ask.dimensions, ask.deadline);
    let submission =
        Submission { queue: ask.queue, tenant: ask.tenant, model: ask.model.to_owned(), job };
    match pool.submit(submission) {
        Ok(()) => {}
        Err(Refused::Full(_)) if ask.queue == QueueKind::Indexing => {
            return Err(InferError::QueueFull);
        }
        Err(refused) => return Err(InferError::Unavailable(inference_pool::refusal(&refused))),
    }
    let waited = notified(ask.watch, &slot.waiter, Some(ask.deadline));
    if waited != Waited::Came(()) {
        slot.abandoned.store(true, Ordering::Release);
        if waited == Waited::Ended {
            return Err(InferError::Ended);
        }
        // The job may have answered between the deadline and the mark.
        if let Some(result) = take(&slot) {
            return result.map_err(InferError::Job);
        }
        return Err(InferError::Unavailable(unavailable(&format!(
            "no inference thread embedded the texts of embedding model {} within their deadline",
            ask.model
        ))));
    }
    take(&slot)
        .unwrap_or_else(|| Err("the inference job gave no result".to_owned()))
        .map_err(InferError::Job)
}

fn take(slot: &Slot) -> Option<Result<Vec<TextOutput>, String>> {
    slot.result.lock().unwrap_or_else(PoisonError::into_inner).take()
}

/// The job of `texts` over `prepared`, which answers in `slot`.
fn job(
    prepared: Arc<PreparedGraph>,
    slot: Arc<Slot>,
    texts: Vec<String>,
    role: Role,
    dimensions: Option<u32>,
    deadline: Instant,
) -> inference_pool::InferJob {
    Box::new(move |run: &mut JobRun<'_>| {
        if slot.cancelled() {
            return Err(JobFailure::Budget);
        }
        let until = Until(deadline);
        let (outcome, failure) =
            run_texts(&prepared, run, &texts, role, dimensions, &until, &*slot);
        *slot.result.lock().unwrap_or_else(PoisonError::into_inner) = Some(outcome);
        slot.waiter.notify();
        failure.map_or(Ok(()), Err)
    })
}

/// Runs the encoder of `prepared` over `texts` on the thread of `run`: the outputs, or why the whole job failed, and
/// the failure the pool counts.
pub(crate) fn run_texts(
    prepared: &PreparedGraph,
    run: &mut JobRun<'_>,
    texts: &[String],
    role: Role,
    dimensions: Option<u32>,
    deadline: &dyn Deadline,
    cancellation: &dyn Cancellation,
) -> (Result<Vec<TextOutput>, String>, Option<JobFailure>) {
    let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
    let request = EmbedRequest { texts: &refs, role, dimensions };
    let parallel = run.parallel;
    let memory = &mut *run.memory;
    let ran = prepared.with_file_model(|file, model| -> Result<_, (String, Option<JobFailure>)> {
        let merges = merges_of(file).map_err(|why| (why, None))?;
        let tokenizer = FileTokenizer::new(file, merges.as_ref()).map_err(|why| (why, None))?;
        let mut budget = Budget::new(deadline, cancellation);
        embed_prepare::encoder(model, &tokenizer, parallel)
            .run(memory, &request, &mut budget)
            .map_err(|e| (e.to_string(), job_failure(&e)))
    });
    match ran {
        // A text without a vector counts among the documents without one, not as a failed job.
        Ok(outputs) => (Ok(outputs), None),
        Err((why, failure)) => (Err(why), failure),
    }
}

/// The failure the pool counts of a whole job.
fn job_failure(e: &JobError) -> Option<JobFailure> {
    match e {
        JobError::Budget(_) => Some(JobFailure::Budget),
        JobError::Dimensions { .. } | JobError::Kind(_) => None,
    }
}
