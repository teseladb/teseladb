//! `$rerank` and `rerank()` with a cross encoder of the catalog (026 FR-086, FR-088, `contracts/rerank.md`, «Dónde
//! corre» and «Topes y presupuestos»): the pairs of query and text are scored on the node's inference threads, never on
//! a reactor.
//!
//! - The command's thread hands one job to the queue of queries of the pool ([`crate::inference_pool`]) and waits for
//!   its answer on a channel of its own, as the work handed to the fold threads answers ([`crate::fold_pool`]): the
//!   reactors go on with their work meanwhile. A full queue answers `EmbeddingInferenceUnavailable`.
//! - The job runs the model's encoder ([`teseladb_embed::encoder::job::Encoder::score`]) within a budget whose deadline
//!   is the operation's `maxTimeMS` and whose cancellation is the operation's, or the command's thread giving up: the
//!   work in flight stops between two nodes of the graph. Past `maxTimeMS` the answer is `MaxTimeMSExpired`.
//! - What the tokens of the pairs cost, the special ones included, is given back with the scores so that the
//!   tenant's `embedTokensPerSecond` counts them.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Instant;

use teseladb_embed::encoder::input::TextTokenizer;
use teseladb_embed::encoder::job::{Embedding, JobError, ScoreRequest, TextOutput};
use teseladb_embed::tokenizer::stream::Scratch;
use teseladb_infer::exec::{Budget, Cancellation, Deadline};
use teseladb_meta::embedding_models::{
    EmbeddingModels, ModelEntry, ModelKind, ModelLevel, ModelState,
};
use teseladb_wire::error::{
    CommandError, EMBEDDING_INFERENCE_UNAVAILABLE, EMBEDDING_MODEL_KIND_MISMATCH,
    EMBEDDING_MODEL_NOT_FOUND, EMBEDDING_MODEL_NOT_READY, INTERRUPTED, MAX_TIME_MS_EXPIRED,
};

use crate::embed_prepare::{self, PreparedGraph};
use crate::inference_pool::{InferencePool, JobFailure, QueueKind, Submission, refusal};
use crate::tenant_limits::{TenantLimiter, embed_refusal};

/// A tokenizer the inference threads share.
pub type SharedTokenizer = Arc<dyn TextTokenizer + Send + Sync>;

/// A cross encoder this node holds: its name in the catalog, its prepared model and its tokenizer.
#[derive(Clone)]
pub struct CrossEncoder {
    /// Its name in the catalog, for `/metrics` and the errors.
    pub name: String,
    /// The prepared model the inference threads share.
    pub prepared: Arc<PreparedGraph>,
    /// Its tokenizer.
    pub tokenizer: SharedTokenizer,
}

/// The limits of one call: the operation's `maxTimeMS`, how long the command waits at most and its cancellation.
#[derive(Clone, Debug)]
pub struct Limits {
    /// When `maxTimeMS` runs out, if the operation has one.
    pub max_until: Option<Instant>,
    /// The latest the command waits for the threads, `max_until` included.
    pub until: Instant,
    /// The operation's cancellation (`killOp`, the client gone).
    pub cancel: Option<Arc<AtomicBool>>,
}

/// The scores of one call, one per text in the order of the texts, and the tokens of its pairs.
#[derive(Clone, Debug, PartialEq)]
pub struct Scored {
    /// One score per text.
    pub scores: Vec<f64>,
    /// The tokens of the pairs, the special ones included.
    pub tokens: u64,
}

/// The newest `READY` version of the cross encoder `name` of the catalog `models`.
///
/// # Errors
///
/// `EmbeddingModelNotFound` for a name the catalog does not have (the default model's alias names the model it stands
/// for), `EmbeddingModelKindMismatch` for a model that is not a cross encoder of the inference threads,
/// `EmbeddingModelNotReady` when no version is `READY`: in the order of the stage's check of the tenant's catalog
/// (`contracts/rerank.md`, «Errores»).
pub fn catalog_entry<'m>(
    models: &'m EmbeddingModels,
    name: &str,
) -> Result<&'m ModelEntry, CommandError> {
    let listed = teseladb_names::catalog_model_name(name);
    let versions = || models.models.values().filter(|e| e.name == listed);
    let Some(newest) = versions().max_by_key(|e| e.version) else {
        return Err(CommandError::new(
            EMBEDDING_MODEL_NOT_FOUND,
            format!("rerank model not found: {name}"),
        ));
    };
    let ready = versions().filter(|e| e.state == ModelState::Ready).max_by_key(|e| e.version);
    let shown = ready.unwrap_or(newest);
    if shown.kind != ModelKind::CrossEncoder || shown.level != ModelLevel::Encoder {
        return Err(CommandError::new(
            EMBEDDING_MODEL_KIND_MISMATCH,
            format!(
                "{} needs a {} model of the inference threads, and {name} is not one",
                teseladb_names::STAGE_RERANK,
                ModelKind::CrossEncoder.name()
            ),
        ));
    }
    ready.ok_or_else(|| {
        CommandError::new(
            EMBEDDING_MODEL_NOT_READY,
            format!("rerank model not ready: {name} is {}", newest.state.name()),
        )
    })
}

/// The cross encoder of `entry` as this node holds it: the model its keeper prepared and the tokenizer its file
/// carries.
///
/// # Errors
///
/// `EmbeddingInferenceUnavailable` when this node holds no prepared copy of the file.
pub fn held(entry: &ModelEntry) -> Result<CrossEncoder, CommandError> {
    let prepared = embed_prepare::prepared(&entry.sha256).ok_or_else(|| {
        CommandError::new(
            EMBEDDING_INFERENCE_UNAVAILABLE,
            format!("this node holds no prepared copy of rerank model {}", entry.name),
        )
    })?;
    let tokenizer = file_tokenizer(&prepared);
    Ok(CrossEncoder { name: entry.name.clone(), prepared, tokenizer })
}

/// The tokenizer a graph model file carries (`contracts/model-catalog.md`, «Tensores de cada ejecutor»), which the
/// keeper built with the prepared model: the texts go through it, and its special tokens are copied once.
struct FileTokenizer {
    prepared: Arc<PreparedGraph>,
    before: Vec<u32>,
    after: Vec<u32>,
    separator: Vec<u32>,
    second_type: Option<usize>,
}

impl TextTokenizer for FileTokenizer {
    fn encode(
        &self,
        text: &str,
        max_tokens: usize,
        scratch: &mut Scratch,
        out: &mut Vec<u32>,
    ) -> bool {
        self.prepared.with_tokenizer(|t| TextTokenizer::encode(t, text, max_tokens, scratch, out))
    }

    fn special_tokens(&self) -> (&[u32], &[u32]) {
        (&self.before, &self.after)
    }

    fn pair_separator(&self) -> &[u32] {
        &self.separator
    }

    fn second_type_from(&self) -> Option<usize> {
        self.second_type
    }
}

/// The tokenizer of the model `prepared` holds.
fn file_tokenizer(prepared: &Arc<PreparedGraph>) -> SharedTokenizer {
    let (before, after, separator, second_type) = prepared.with_tokenizer(|t| {
        let (before, after) = TextTokenizer::special_tokens(t);
        (before.to_vec(), after.to_vec(), t.pair_separator().to_vec(), t.second_type_from())
    });
    Arc::new(FileTokenizer {
        prepared: Arc::clone(prepared),
        before,
        after,
        separator,
        second_type,
    })
}

/// The `embedTokensPerSecond` of the tenant of a call (026 FR-071, FR-088).
#[derive(Clone, Copy, Debug)]
pub struct Quota<'a> {
    /// The node's limits of the tenants.
    pub limiter: &'a TenantLimiter,
    /// The tenant's `embedTokensPerSecond`; 0 is no limit.
    pub rate: u64,
    /// The tenant's name, for the error.
    pub tenant_name: &'a str,
}

/// [`score`] within the tenant's `embedTokensPerSecond`: a tenant that owes more than the wait its limit allows is
/// refused before anything is scored, and the tokens of the pairs scored count after.
///
/// # Errors
///
/// `EmbeddingQuotaExceeded` for a tenant past its limit, and the errors of [`score`].
pub fn score_within_quota(
    pool: &InferencePool,
    tenant: u32,
    model: &CrossEncoder,
    pairs: (&str, &[&str]),
    limits: &Limits,
    quota: &Quota<'_>,
) -> Result<Scored, CommandError> {
    let limiter = quota.limiter;
    limiter
        .embed_query(tenant, quota.rate, limiter.now())
        .map_err(|_| embed_refusal(quota.tenant_name, quota.rate))?;
    let scored = score(pool, tenant, model, pairs.0, pairs.1, limits)?;
    limiter.embed_spend(tenant, quota.rate, scored.tokens, limiter.now());
    Ok(scored)
}

/// The deadline of a job: `maxTimeMS` of its operation.
struct JobDeadline(Option<Instant>);

impl Deadline for JobDeadline {
    fn expired(&self) -> bool {
        self.0.is_some_and(|d| Instant::now() >= d)
    }
}

/// The cancellation of a job: its operation's, or the command's thread that stopped waiting for it.
struct JobCancel {
    operation: Option<Arc<AtomicBool>>,
    abandoned: Arc<AtomicBool>,
}

impl Cancellation for JobCancel {
    fn cancelled(&self) -> bool {
        self.abandoned.load(Ordering::Acquire)
            || self.operation.as_ref().is_some_and(|c| c.load(Ordering::Acquire))
    }
}

/// What a job sends back.
type JobAnswer = Result<Vec<TextOutput>, JobError>;

/// Scores `query` against each of `texts` with `model` on the threads of `pool`, for `tenant`, within `limits`.
///
/// # Errors
///
/// `EmbeddingInferenceUnavailable` when the queue of queries is full, the threads stopped, they did not answer before
/// `limits.until` or a pair could not be scored; `MaxTimeMSExpired` past `maxTimeMS`.
pub fn score(
    pool: &InferencePool,
    tenant: u32,
    model: &CrossEncoder,
    query: &str,
    texts: &[&str],
    limits: &Limits,
) -> Result<Scored, CommandError> {
    if texts.is_empty() {
        return Ok(Scored { scores: Vec::new(), tokens: 0 });
    }
    let (tx, rx) = mpsc::channel::<JobAnswer>();
    let abandoned = Arc::new(AtomicBool::new(false));
    let job = {
        let (model, abandoned) = (model.clone(), Arc::clone(&abandoned));
        let (query, texts) = (query.to_owned(), texts.iter().map(|t| (*t).to_owned()).collect());
        let (deadline, operation) = (limits.max_until, limits.cancel.clone());
        Box::new(move |run: &mut crate::inference_pool::JobRun<'_>| {
            let texts: Vec<String> = texts;
            let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
            let request = ScoreRequest { query: &query, texts: &refs };
            let (deadline, cancel) = (JobDeadline(deadline), JobCancel { operation, abandoned });
            let mut budget = Budget::new(&deadline, &cancel);
            let parallel = run.parallel;
            let memory = &mut *run.memory;
            let tokenizer: &dyn TextTokenizer = model.tokenizer.as_ref();
            let answer = model.prepared.with_model(|m| {
                embed_prepare::encoder(m, tokenizer, parallel).score(memory, &request, &mut budget)
            });
            let failure = job_failure(&answer);
            // The command may have stopped waiting: its answer then goes nowhere.
            let _ = tx.send(answer);
            failure.map_or(Ok(()), Err)
        })
    };
    let submission = Submission { queue: QueueKind::Query, tenant, model: model.name.clone(), job };
    pool.submit(submission).map_err(|r| refusal(&r))?;
    let answer = wait(&rx, limits, &model.name);
    if answer.is_err() {
        abandoned.store(true, Ordering::Release);
    }
    scored(answer?, limits, &model.name)
}

/// Why a job failed, for `teseladb_inference_jobs_failed_total`: its budget, or a pair its thread's memory did not
/// hold (a pair that could not be written has no tokens).
fn job_failure(answer: &JobAnswer) -> Option<JobFailure> {
    match answer {
        Err(JobError::Budget(_)) => Some(JobFailure::Budget),
        Err(_) => None,
        Ok(texts) => {
            texts.iter().any(|t| t.result.is_err() && t.tokens > 0).then_some(JobFailure::Memory)
        }
    }
}

/// The job's answer, waited for until `limits.until`.
fn wait(
    rx: &mpsc::Receiver<JobAnswer>,
    limits: &Limits,
    model: &str,
) -> Result<JobAnswer, CommandError> {
    let left = limits.until.saturating_duration_since(Instant::now());
    match rx.recv_timeout(left) {
        Ok(answer) => Ok(answer),
        Err(RecvTimeoutError::Timeout) => Err(out_of_time(limits, model)),
        Err(RecvTimeoutError::Disconnected) => Err(CommandError::new(
            EMBEDDING_INFERENCE_UNAVAILABLE,
            format!("the inference threads stopped before they scored with rerank model {model}"),
        )),
    }
}

/// The answer when the job's budget stopped it or the time ran out: `Interrupted` for an operation cancelled,
/// `MaxTimeMSExpired` past `maxTimeMS`, otherwise no thread served the job in time.
fn out_of_time(limits: &Limits, model: &str) -> CommandError {
    if limits.cancel.as_ref().is_some_and(|c| c.load(Ordering::Acquire)) {
        return CommandError::new(INTERRUPTED, "operation was interrupted");
    }
    if limits.max_until.is_some_and(|m| Instant::now() >= m) {
        return CommandError::new(MAX_TIME_MS_EXPIRED, "operation exceeded time limit");
    }
    CommandError::new(
        EMBEDDING_INFERENCE_UNAVAILABLE,
        format!("no inference thread scored with rerank model {model} within the deadline"),
    )
}

/// The scores and the tokens of a job's answer.
fn scored(answer: JobAnswer, limits: &Limits, model: &str) -> Result<Scored, CommandError> {
    let texts = match answer {
        Ok(texts) => texts,
        Err(JobError::Budget(_)) => return Err(out_of_time(limits, model)),
        Err(e) => {
            return Err(CommandError::new(
                EMBEDDING_INFERENCE_UNAVAILABLE,
                format!("rerank model {model} did not score: {e}"),
            ));
        }
    };
    let tokens = texts.iter().map(|t| t.tokens as u64).sum();
    let mut scores = Vec::with_capacity(texts.len());
    for (i, t) in texts.into_iter().enumerate() {
        match t.result {
            Ok(Embedding::Score(s)) => scores.push(f64::from(s)),
            Ok(_) => {
                return Err(CommandError::new(
                    EMBEDDING_INFERENCE_UNAVAILABLE,
                    format!("rerank model {model} gave no score for text {i}"),
                ));
            }
            Err(why) => {
                return Err(CommandError::new(
                    EMBEDDING_INFERENCE_UNAVAILABLE,
                    format!("rerank model {model} could not score text {i}: {why}"),
                ));
            }
        }
    }
    Ok(Scored { scores, tokens })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use teseladb_meta::embedding_models::{
        EmbeddingModels, ModelEntry, ModelKind, ModelLevel, ModelSource, ModelState,
    };
    use teseladb_wire::error::{
        EMBEDDING_MODEL_KIND_MISMATCH, EMBEDDING_MODEL_NOT_FOUND, EMBEDDING_MODEL_NOT_READY,
    };

    use super::catalog_entry;

    const STATIC: &str = teseladb_names::MODEL_STATIC_MULTILINGUAL_1;
    const CROSS: &str = teseladb_names::MODEL_CROSS_ENCODER_EN_1;

    fn entry(name: &str, level: ModelLevel, kind: ModelKind, state: ModelState) -> ModelEntry {
        ModelEntry {
            name: name.to_owned(),
            version: 1,
            level,
            kind,
            executor: "static".to_owned(),
            architecture: Vec::new(),
            sha256: [u8::try_from(name.len()).unwrap_or(0); 32],
            dimensions: 256,
            matryoshka_dimensions: Vec::new(),
            tokenizer: 0,
            tokenizer_version: 1,
            max_tokens: 512,
            pooling: 1,
            normalize: true,
            query_prefix: String::new(),
            document_prefix: String::new(),
            license: "MIT".to_owned(),
            origin: "origin@1".to_owned(),
            source: ModelSource::Builtin,
            state,
            pinned_by: BTreeMap::new(),
            memory_bytes: 0,
            operator_set: 0,
        }
    }

    fn catalog(entries: &[ModelEntry]) -> EmbeddingModels {
        let mut models = EmbeddingModels::default();
        for e in entries {
            models.models.insert(e.key(), e.clone());
        }
        models
    }

    /// F003 (`contracts/rerank.md`, «Errores»): `rerank()` and the node's `$rerank` resolve the default model's alias to
    /// the static model of the catalog, a model of another kind; the kind is answered before the state, as the
    /// stage's check of the tenant's catalog answers.
    #[test]
    fn a_model_of_the_catalog_of_another_kind_is_a_kind_mismatch() {
        let models = catalog(&[
            entry(STATIC, ModelLevel::Static, ModelKind::Embedding, ModelState::Ready),
            entry(CROSS, ModelLevel::Encoder, ModelKind::CrossEncoder, ModelState::Ready),
            entry(
                "acme/embedder",
                ModelLevel::Encoder,
                ModelKind::Embedding,
                ModelState::Registering,
            ),
        ]);
        let code =
            |name: &str| catalog_entry(&models, name).map(|e| e.name.clone()).map_err(|e| e.code);
        assert_eq!(code(teseladb_names::MODEL_DEFAULT), Err(EMBEDDING_MODEL_KIND_MISMATCH));
        assert_eq!(code(STATIC), Err(EMBEDDING_MODEL_KIND_MISMATCH));
        assert_eq!(code("acme/embedder"), Err(EMBEDDING_MODEL_KIND_MISMATCH));
        assert_eq!(code("acme/none"), Err(EMBEDDING_MODEL_NOT_FOUND));
        assert_eq!(code(CROSS), Ok(CROSS.to_owned()));
        let registering = catalog(&[entry(
            CROSS,
            ModelLevel::Encoder,
            ModelKind::CrossEncoder,
            ModelState::Registering,
        )]);
        assert_eq!(
            catalog_entry(&registering, CROSS).map(|_| ()).map_err(|e| e.code),
            Err(EMBEDDING_MODEL_NOT_READY)
        );
    }
}
