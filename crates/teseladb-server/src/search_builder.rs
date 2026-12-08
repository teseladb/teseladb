//! The builder of the node's search indexes (011 FR-014, T040): a task of a shard with its own
//! backend that fills each new index, or each new definition version, over the documents already
//! written, outside the command that created it. It runs in an engine thread in the background's
//! scheduling group (023 FR-025), so a build takes the shard only in the background's share.
//! Meanwhile `$listSearchIndexes` shows the index `BUILDING` and its queries are refused as the
//! reference search server refuses them in `INITIAL_SYNC` (an older definition keeps serving while
//! a new one builds); at the end the index is `READY`.
//!
//! The documents of an index with automatic embedding fields are embedded as its segments apply each version (026
//! FR-028, FR-031), on the core that applies it, with the source of this module: [`with_embedder`] binds each model
//! the index pins to this process's copy of its file, one per process ([`embed_models::static_model`]), and hands
//! the indexer a [`PinnedSource`] whose jobs are `teseladb-embed`'s static job ([`StaticJob`], T076) wrapped here, so
//! that `teseladb-embed` does not depend on `teseladb-search`. A job reads the document's text with the model's
//! document prefix, cuts it at the model's longest input (FR-021) and, for an index of one of the model's Matryoshka
//! dimensions, takes the first ones normalized again ([`cut_dimensions`]). An index without such fields never comes
//! here (FR-047). A model this node cannot run yet (its copy is not here, or it is of level 2 or 3) leaves the batch
//! unapplied with the error a query would get, and the next pass tries again.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use teseladb_embed::query::cut_dimensions;
use teseladb_embed::static_model::job::{JobProgress, StaticJob};
use teseladb_embed::tokenizer::stream::{Progress as TokenProgress, Scratch, Tokenizer};
use teseladb_meta::indexes::SearchModelPin;
use teseladb_search::definition::AutoEmbedField;
use teseladb_search::embed_source::{EmbedJob, EmbedSource, Progress};
use teseladb_search::segment::manifest::ModelPin;
use teseladb_wire::commands::search_indexes::build_pending;
use teseladb_wire::commands::{ApplyEmbedded, Backend, Shared, lock};
use teseladb_wire::error::{CommandError, EMBEDDING_MODEL_NOT_READY, EMBEDDING_MODEL_REJECTED};

use crate::backend::ServerBackend;
use crate::client_tasks::{Task, TaskStop, spawn_background};
use crate::embed_models::{self, LoadedStatic};

/// The tokens a step of a document's job reads at most before the indexer checks its time.
pub const STEP_TOKENS: u32 = 256;

/// Batches whose indexes were bound to their models' tables, since the process started.
static BINDINGS: AtomicU64 = AtomicU64::new(0);
/// Jobs those batches handed out.
static JOBS: AtomicU64 = AtomicU64::new(0);

/// The batches bound to their models' tables and the jobs handed out since the process started.
#[must_use]
pub fn embed_calls() -> (u64, u64) {
    (BINDINGS.load(Ordering::Relaxed), JOBS.load(Ordering::Relaxed))
}

/// The pin a segment's manifest records for `pin` (026 FR-017, `AddPinned`): the catalog's name, version and
/// SHA-256 of the file.
#[must_use]
pub fn manifest_pin(pin: &SearchModelPin) -> ModelPin {
    ModelPin { name: pin.name.clone(), version: u64::from(pin.version), sha256: Some(pin.sha256) }
}

/// The models an index pins, bound to this process's copies of their files.
struct Bound {
    pin: SearchModelPin,
    model: Arc<LoadedStatic>,
}

/// The limits of the embeddings of the tenant whose index a batch belongs to (026 FR-071).
pub struct TenantBudget<'l> {
    /// The node's limiter, whose bucket of the tenant's tokens every core takes from.
    pub limiter: &'l crate::tenant_limits::TenantLimiter,
    /// The tenant.
    pub tenant: u32,
    /// `embedTokensPerSecond`; 0 is no limit.
    pub rate: u64,
    /// `maxPassagesPerIndex`, if it has one.
    pub cap: Option<u64>,
}

impl TenantBudget<'_> {
    /// Waits, before a batch, for the tokens the tenant owes: its embedding is held back and its writes are not
    /// (FR-071). The wait counts in the tenant's throttled time.
    fn wait_for_tokens(&self) {
        if self.rate == 0 {
            return;
        }
        let wait = self.limiter.embed_wait(self.tenant, self.limiter.now());
        if wait > Duration::ZERO {
            self.limiter.throttle(self.tenant, wait);
            teseladb_io::engine::wait::sleep(wait);
        }
    }
}

/// Runs `apply` with the source of the models `pins` names (FR-028, FR-031), within the limits of the embeddings
/// of the index's tenant, `budget` (FR-071).
///
/// # Errors
///
/// `EmbeddingModelNotReady` when this process does not hold the copy of a pinned model (still being made, a model of
/// level 2 or 3, or a built-in model while the binary carries no table), and what `apply` answers.
pub fn with_embedder(
    budget: Option<TenantBudget<'_>>,
    pins: &[SearchModelPin],
    apply: &mut ApplyEmbedded<'_>,
) -> Result<(), CommandError> {
    BINDINGS.fetch_add(1, Ordering::Relaxed);
    let mut bound = Vec::with_capacity(pins.len());
    for pin in pins {
        let Some(model) = embed_models::static_model(&pin.sha256) else {
            return Err(CommandError::new(
                EMBEDDING_MODEL_NOT_READY,
                format!(
                    "embedding model {} version {} cannot embed documents on this node: it does not hold its copy",
                    pin.name, pin.version
                ),
            ));
        };
        bound.push(Bound { pin: pin.clone(), model });
    }
    let mut source = PinnedSource { bound: &bound, budget, waited: false };
    apply(Some(&mut source))
}

/// The source of the jobs of one batch: the models the index pins, bound to their files, and the tenant's limits.
pub struct PinnedSource<'m> {
    bound: &'m [Bound],
    budget: Option<TenantBudget<'m>>,
    /// Whether the batch waited for the tokens the tenant owes: at its first job, so that a batch that embeds nothing
    /// (no change, and documents that wait for room under the tenant's cap) does not wait.
    waited: bool,
}

impl<'m> EmbedSource for PinnedSource<'m> {
    type Job = DocumentJob<'m>;

    fn job(&mut self, field: &AutoEmbedField) -> DocumentJob<'m> {
        if !self.waited {
            self.waited = true;
            if let Some(b) = &self.budget {
                b.wait_for_tokens();
            }
        }
        JOBS.fetch_add(1, Ordering::Relaxed);
        let name = field.catalog_name();
        let dims = field.dimensions.and_then(|d| usize::try_from(d).ok());
        let Some(b) = self.bound.iter().find(|b| b.pin.name == name) else {
            return DocumentJob::none();
        };
        DocumentJob::of(&b.model, dims).unwrap_or_else(|_| DocumentJob::none())
    }

    fn step_tokens(&self) -> u32 {
        STEP_TOKENS
    }

    fn passage_cap(&self) -> Option<u64> {
        self.budget.as_ref().and_then(|b| b.cap)
    }

    /// A second of the tenant's `embedTokensPerSecond`: the batch waited for what the tenant owed before its first
    /// job, so it embeds about a second's worth and the next batch waits about a second (FR-071).
    fn token_room(&self) -> Option<u64> {
        self.budget.as_ref().and_then(|b| (b.rate > 0).then_some(b.rate))
    }

    fn spent(&mut self, tokens: u64) {
        if let Some(b) = &self.budget {
            b.limiter.embed_spend(b.tenant, b.rate, tokens, b.limiter.now());
        }
    }
}

/// `--embed-job-memory-bytes`, as the node's options set it; 0 until they do, which reads as the option's default.
static JOB_MEMORY: AtomicU64 = AtomicU64::new(0);

/// Sets `--embed-job-memory-bytes`: the memory a document's job keeps from one text to the next (026 FR-028, FR-049).
pub fn set_job_memory(bytes: u64) {
    JOB_MEMORY.store(bytes, Ordering::Relaxed);
}

/// `--embed-job-memory-bytes`.
fn job_memory() -> u64 {
    match JOB_MEMORY.load(Ordering::Relaxed) {
        0 => crate::cli::EmbedOpts::default().job_memory_bytes,
        bytes => bytes,
    }
}

/// `teseladb-embed`'s static job as the indexer runs it: with the model's document prefix, and cut to the index's
/// dimensions. What it holds counts in `teseladb_embed_jobs_bytes` while it lives (026 FR-049): none of it grows with
/// the text (the text is never copied, the prefix goes before it in place), and a job past `--embed-job-memory-bytes`
/// gives the room back before its next text.
pub struct DocumentJob<'m> {
    /// The job, and what the index asks of it; `None` for a field this source cannot embed, which gives no vector.
    inner: Option<Inner<'m>>,
}

struct Inner<'m> {
    /// The static job, which reads the model's document prefix before each text.
    job: StaticJob<'m>,
    /// The model's tokenizer and its scratch memory, for the token counts of `chunking`.
    tokenizer: Tokenizer<'m>,
    scratch: Scratch,
    dimensions: usize,
    normalize: bool,
    /// Bytes this job counts now in `teseladb_embed_jobs_bytes`.
    counted: u64,
}

impl Inner<'_> {
    /// Bytes the job holds: the static job's and the scratch memory of the token counts.
    fn memory_bytes(&self) -> u64 {
        (self.job.memory_bytes() + self.scratch.bytes()) as u64
    }

    /// Counts in `teseladb_embed_jobs_bytes` what the job holds now.
    fn count_memory(&mut self) {
        let now = self.memory_bytes();
        match now.cmp(&self.counted) {
            std::cmp::Ordering::Greater => {
                crate::embed_metrics::job_memory_taken(now - self.counted)
            }
            std::cmp::Ordering::Less => {
                crate::embed_metrics::job_memory_released(self.counted - now)
            }
            std::cmp::Ordering::Equal => {}
        }
        self.counted = now;
    }

    /// Between two texts: past `--embed-job-memory-bytes`, gives back the room its buffers grew to.
    fn keep_within_limit(&mut self) {
        if self.memory_bytes() > job_memory() {
            self.job.release_memory();
            self.scratch = Scratch::new();
        }
        self.count_memory();
    }
}

impl Drop for DocumentJob<'_> {
    fn drop(&mut self) {
        if let Some(i) = &self.inner {
            crate::embed_metrics::job_memory_released(i.counted);
        }
    }
}

impl<'m> DocumentJob<'m> {
    fn none() -> DocumentJob<'m> {
        DocumentJob { inner: None }
    }

    /// The job of `model` for an index of `dimensions` (the model's own when `None`).
    ///
    /// # Errors
    ///
    /// The reason a view of the file does not build, which a file read whole does not have; dimensions the model
    /// does not give.
    pub fn of(
        model: &'m LoadedStatic,
        dimensions: Option<usize>,
    ) -> Result<DocumentJob<'m>, CommandError> {
        let file = model.model();
        let rejected = |e: String| CommandError::new(EMBEDDING_MODEL_REJECTED, e);
        let data = model.bytes();
        let tokenizer = file.tokenizer(data).map_err(|e| rejected(e.to_string()))?;
        let table = file.table(data).map_err(|e| rejected(e.to_string()))?;
        let own = file.dimensions();
        let dimensions = dimensions.unwrap_or(own);
        let cut = file.matryoshka_dimensions().iter().any(|&m| m as usize == dimensions);
        if dimensions != own && !cut {
            return Err(rejected(format!(
                "the index asks for {dimensions} dimensions of a model of {own}"
            )));
        }
        let normalize = table.normalize();
        let job = StaticJob::new(tokenizer, table, crate::embed_query::kernel())
            .with_prefix(file.document_prefix());
        let scratch = Scratch::new();
        let mut inner = Inner { job, tokenizer, scratch, dimensions, normalize, counted: 0 };
        inner.count_memory();
        Ok(DocumentJob { inner: Some(inner) })
    }
}

impl EmbedJob for DocumentJob<'_> {
    fn start(&mut self) {
        if let Some(i) = &mut self.inner {
            i.keep_within_limit();
            i.job.start();
        }
    }

    fn step(&mut self, text: &str, budget: u32) -> Progress {
        let Some(i) = &mut self.inner else { return Progress::Done };
        let progress = match i.job.step(text, budget) {
            JobProgress::More => Progress::More,
            JobProgress::Done => Progress::Done,
        };
        i.count_memory();
        // A step holds the core no longer than its budget (026 FR-028): the shard's other tasks run between two steps
        // once the engine asks for it, `/metrics` among them while a large document is embedded.
        teseladb_io::engine::wait::yield_if_asked();
        progress
    }

    fn finish(&mut self, out: &mut Vec<f32>) -> bool {
        let Some(i) = &mut self.inner else {
            out.clear();
            return false;
        };
        if !i.job.finish(out) {
            return false;
        }
        if out.len() == i.dimensions {
            return true;
        }
        match cut_dimensions(std::mem::take(out), i.dimensions, i.normalize) {
            Some(v) => {
                *out = v;
                true
            }
            None => false,
        }
    }

    fn tokens(&self) -> u64 {
        self.inner.as_ref().map_or(0, |i| i.job.tokens())
    }

    fn clipped(&self) -> bool {
        self.inner.as_ref().is_some_and(|i| i.job.clipped())
    }

    /// The tokens of `text` with the model's tokenizer, without its document prefix: `chunking`
    /// counts a passage's own tokens (026 FR-022).
    fn count_tokens(&mut self, text: &str) -> usize {
        let Some(i) = &mut self.inner else { return text.split_whitespace().count() };
        let mut stream = i.tokenizer.stream(text, &mut i.scratch);
        let tokens = loop {
            if let TokenProgress::Done(summary) = stream.step(&i.tokenizer, usize::MAX, &mut |_| {})
            {
                break summary.tokens;
            }
        };
        i.count_memory();
        // The chunker counts a piece at a time: the shard's other tasks run between two pieces as between two steps.
        teseladb_io::engine::wait::yield_if_asked();
        tokens
    }
}

/// How often the builder looks at the catalog for indexes to build: other nodes create indexes
/// too, so it cannot wait only for this node's commands.
pub const BUILD_EVERY: Duration = Duration::from_millis(250);

/// Longest a pass waits for the ranges to reach their marks: a pass that runs out (ranges
/// without a leader, a node stopping) ends and the next one starts over, so the task sees the
/// node's stop.
pub const PASS_LIMIT: Duration = Duration::from_secs(5);

/// Starts the builder over `backend` on `shard`; from now on the node's commands leave the
/// building to it. `None` when no engine runs.
pub fn spawn(backend: ServerBackend, shared: Arc<Shared>, shard: u32) -> Option<Task> {
    lock(&shared).search.set_background();
    spawn_background(shard, Box::new(move |stop: &TaskStop| run(backend, &shared, stop)))
}

/// How often the builder logs the same reason a pass stopped while it keeps stopping there.
pub const STOP_LOG_EVERY: Duration = Duration::from_secs(30);

/// What the builder last logged of a pass that stopped, and when.
#[derive(Debug, Default)]
pub struct StopLog {
    last: Option<(String, std::time::Instant)>,
}

impl StopLog {
    /// Whether a pass that stopped with `errmsg` at `now` is logged: a new reason at once, the same one every
    /// [`STOP_LOG_EVERY`]. The indexes after the one that stops it are not brought up in that pass (F018).
    pub fn should_log(&mut self, errmsg: &str, now: std::time::Instant) -> bool {
        let due = match &self.last {
            Some((m, at)) => m != errmsg || now.duration_since(*at) >= STOP_LOG_EVERY,
            None => true,
        };
        if due {
            self.last = Some((errmsg.to_owned(), now));
        }
        due
    }

    /// A pass that ended: the next stop is logged at once.
    pub fn passed(&mut self) {
        self.last = None;
    }
}

fn run(mut backend: ServerBackend, shared: &Shared, stop: &TaskStop) {
    let mut stops = StopLog::default();
    while !stop.stopped() {
        let limit = u64::try_from(PASS_LIMIT.as_millis()).unwrap_or(u64::MAX);
        backend.set_deadline(Some(backend.now_micros() / 1000 + limit));
        // A pass that fails (no leader for a range, its time out) goes again at the next one; the node logs why.
        match build_pending(&mut backend, shared) {
            Ok(_) => stops.passed(),
            Err(e) if stops.should_log(&e.errmsg, std::time::Instant::now()) => {
                crate::log::defer_failure(
                    crate::log::Level::Warn,
                    "a pass of the search index builder stopped",
                    &e.errmsg,
                );
            }
            Err(_) => {}
        }
        backend.set_deadline(None);
        // Its reads of the indexes no longer hold back their changes (009 FR-006).
        backend.end_operation();
        stop.pause(BUILD_EVERY);
    }
}

#[cfg(test)]
pub(crate) mod tests;
