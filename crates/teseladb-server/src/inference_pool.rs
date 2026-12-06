//! The inference threads of a node (026 FR-082, FR-124, `contracts/encoder.md`, «Hilos de inferencia»): the threads,
//! outside the engine and the reactors, where the models of level 2 run.
//!
//! - `--inference-threads` threads, started here under the exception of 023 FR-026 that `scripts/check-deps.sh`
//!   admits, as the fold threads of [`crate::fold_pool`] are. Without `--inference-cpu-list` they run like those, with
//!   `SCHED_IDLE` and no CPU of their own among the node's CPUs, so a reactor that wakes takes its CPU back; with it,
//!   pinned to those CPUs, which may not be the reactors' ([`check_cpu_list`]: the node does not start).
//! - A reactor hands jobs to two queues, one of queries and one of indexing ([`QueueKind`]), each bounded: a full queue
//!   of queries is answered with `EmbeddingInferenceUnavailable` ([`refusal`]) and a full queue of indexing gives the
//!   job back, whose texts stay pending in their queue (FR-069). A thread takes a job of one queue and then one of the
//!   other when both have work, and within each queue the tenants take turns.
//! - A job of the queue of queries takes up to `--inference-job-threads` of the threads free when it starts, and splits
//!   the work of its large operators over them through the parallel trait of `teseladb-infer` ([`JobThreads`]); a job
//!   of indexing runs on its thread alone. The threads lent to a job wait for its next split actively for at most
//!   [`SPLIT_SPIN`] and then block; with the queues empty every thread is blocked.
//! - Each thread has its share of `--inference-memory-bytes`, back at rest after each job: a job that does not fit
//!   fails alone, and its texts stay without vector with that reason.
//! - `--inference-cpu-quota` below 100 % makes a thread rest after each job in proportion to the time it worked.
//! - `/metrics` gives `teseladb_inference_*` ([`crate::embed_metrics`]).

use std::collections::{BTreeMap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use teseladb_embed::encoder::job::ThreadMemory;
use teseladb_infer::exec::Parallel;
use teseladb_sys::process::Cpus;
use teseladb_sys::task_board::{self, Helper, Owner};
use teseladb_wire::error::{CommandError, EMBEDDING_INFERENCE_UNAVAILABLE};

/// The most inference threads a node starts.
pub const MOST_THREADS: usize = 256;
/// The jobs each queue holds for each thread by default.
const QUEUE_JOBS_PER_THREAD: usize = 16;
/// How long a thread lent to a job waits actively for the job's next split before it blocks (FR-124): long enough
/// for the gap between two operators of a model, short enough that a job that stopped splitting leaves its threads.
pub const SPLIT_SPIN: Duration = Duration::from_micros(50);
/// The log line of a job that panicked.
pub const JOB_PANICKED_ID: i32 = 9_026_017;

/// The two queues between the reactors and the threads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum QueueKind {
    /// The texts of queries: the query with text, `embed()`, `rerank()`, `$rerank` and `POST /v1/embeddings`.
    Query,
    /// The texts the leaders of the indexes embed.
    Indexing,
}

impl QueueKind {
    /// Its label in `/metrics`.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            QueueKind::Query => "query",
            QueueKind::Indexing => "indexing",
        }
    }

    fn slot(self) -> usize {
        match self {
            QueueKind::Query => 0,
            QueueKind::Indexing => 1,
        }
    }

    fn other(self) -> QueueKind {
        match self {
            QueueKind::Query => QueueKind::Indexing,
            QueueKind::Indexing => QueueKind::Query,
        }
    }
}

/// Why a job failed (`teseladb_inference_jobs_failed_total{reason}`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum JobFailure {
    /// It did not fit in its thread's memory.
    Memory,
    /// Its budget stopped it: cancelled, past its deadline or out of nodes.
    Budget,
    /// An index out of the range of its axis.
    IndexOutOfRange,
    /// A value that is not a finite number.
    NonFinite,
}

impl JobFailure {
    /// Its label in `/metrics`.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            JobFailure::Memory => "memory",
            JobFailure::Budget => "budget",
            JobFailure::IndexOutOfRange => "index",
            JobFailure::NonFinite => "non_finite",
        }
    }
}

/// What a job runs with on its thread.
pub struct JobRun<'a> {
    /// The thread's memory, at rest when the job starts.
    pub memory: &'a mut ThreadMemory,
    /// The threads of the job, for the split of its operators.
    pub parallel: &'a dyn Parallel,
}

/// A job: it runs once on an inference thread.
pub type InferJob = Box<dyn for<'a> FnOnce(&mut JobRun<'a>) -> Result<(), JobFailure> + Send>;

/// A job for one of the queues.
pub struct Submission {
    /// Its queue.
    pub queue: QueueKind,
    /// The tenant whose texts it embeds.
    pub tenant: u32,
    /// The model it runs, for `/metrics`.
    pub model: String,
    /// The job.
    pub job: InferJob,
}

/// A job the threads did not take, given back.
pub enum Refused {
    /// Its queue is full.
    Full(Submission),
    /// The threads stopped.
    Stopped(Submission),
}

/// The answer to a query whose job the threads did not take (`contracts/options-metrics.md`, «Errores»).
#[must_use]
pub fn refusal(r: &Refused) -> CommandError {
    let why = match r {
        Refused::Full(_) => "the queue of queries of the inference threads is full",
        Refused::Stopped(_) => "the inference threads stopped",
    };
    CommandError::new(EMBEDDING_INFERENCE_UNAVAILABLE, why)
}

/// The options of the inference threads (`--inference-*`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PoolOpts {
    /// `--inference-threads`: 0 by default, no thread.
    pub threads: usize,
    /// `--inference-cpu-list`: their own CPUs; empty, the node's with `SCHED_IDLE`.
    pub cpu_list: Vec<usize>,
    /// `--inference-cpu-quota`, in percent of a CPU per thread: 100 by default.
    pub cpu_quota_percent: u32,
    /// `--inference-memory-bytes`: the memory of all the threads, without the weights; 1 GiB by default.
    pub memory_bytes: u64,
    /// `--inference-job-threads`: the threads a job of the queue of queries may take; 1 by default.
    pub job_threads: usize,
    /// The jobs each queue holds; 0 for [`QUEUE_JOBS_PER_THREAD`] per thread.
    pub queue_jobs: usize,
}

impl Default for PoolOpts {
    fn default() -> Self {
        PoolOpts {
            threads: 0,
            cpu_list: Vec::new(),
            cpu_quota_percent: 100,
            memory_bytes: 1 << 30,
            job_threads: 1,
            queue_jobs: 0,
        }
    }
}

/// Refuses an inference CPU list that names a CPU of the reactors (`reactors`, empty when they are not pinned).
///
/// # Errors
///
/// The CPUs both name.
pub fn check_cpu_list(list: &[usize], reactors: &[usize]) -> Result<(), String> {
    let shared: Vec<String> =
        list.iter().filter(|c| reactors.contains(c)).map(ToString::to_string).collect();
    if shared.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "--inference-cpu-list names CPUs of the reactors ({}): the inference threads need CPUs of their own",
            shared.join(",")
        ))
    }
}

/// A job in its queue.
struct Queued {
    tenant: u32,
    model: String,
    job: InferJob,
}

/// One queue: the jobs of each tenant in order, the tenants by turns.
#[derive(Default)]
struct TenantQueue {
    jobs: BTreeMap<u32, VecDeque<Queued>>,
    turns: VecDeque<u32>,
    len: usize,
}

impl TenantQueue {
    fn push(&mut self, q: Queued) {
        let tenant = q.tenant;
        let jobs = self.jobs.entry(tenant).or_default();
        if jobs.is_empty() {
            self.turns.push_back(tenant);
        }
        jobs.push_back(q);
        self.len += 1;
    }

    fn pop(&mut self) -> Option<Queued> {
        let tenant = self.turns.pop_front()?;
        let jobs = self.jobs.get_mut(&tenant)?;
        let q = jobs.pop_front()?;
        if jobs.is_empty() {
            self.jobs.remove(&tenant);
        } else {
            self.turns.push_back(tenant);
        }
        self.len -= 1;
        Some(q)
    }
}

#[derive(Default)]
struct State {
    queues: [TenantQueue; 2],
    /// The threads waiting for work, in the order they began to wait.
    idle: VecDeque<usize>,
    /// The threads lent to a job, with the board of the job.
    lent: BTreeMap<usize, Helper>,
    stop: bool,
}

/// What each thread counts.
#[derive(Default)]
struct ThreadCounts {
    busy_nanos: AtomicU64,
    memory_in_use: AtomicU64,
}

struct Shared {
    state: Mutex<State>,
    work: Condvar,
    capacity: usize,
    job_threads: usize,
    quota_percent: u32,
    thread_bytes: usize,
    counts: Vec<ThreadCounts>,
    busy: AtomicUsize,
    /// Jobs run and their seconds, by model and queue.
    jobs: Mutex<BTreeMap<(String, QueueKind), (u64, f64)>>,
    /// Jobs failed, by model and reason.
    failed: Mutex<BTreeMap<(String, JobFailure), u64>>,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The next job for a thread whose last job was of `last`: the other queue first when it has one.
    fn take(st: &mut State, last: QueueKind) -> Option<(QueueKind, Queued)> {
        let first = last.other();
        [first, last].into_iter().find_map(|k| st.queues[k.slot()].pop().map(|q| (k, q)))
    }
}

/// The inference threads of a node. They stop when the last holder lets go of it.
pub struct InferencePool {
    shared: Arc<Shared>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

impl std::fmt::Debug for InferencePool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InferencePool").field("threads", &self.shared.counts.len()).finish()
    }
}

impl InferencePool {
    /// Starts the threads of `opts` on the node's CPUs `node_cpus` (`None`: where this thread may run); `None` for no
    /// thread, or when the system starts none.
    #[must_use]
    pub fn start(opts: &PoolOpts, node_cpus: Option<Cpus>) -> Option<Arc<InferencePool>> {
        let threads = opts.threads.min(MOST_THREADS);
        if threads == 0 {
            return None;
        }
        let capacity = match opts.queue_jobs {
            0 => QUEUE_JOBS_PER_THREAD * threads,
            n => n,
        };
        let shared = Arc::new(Shared {
            state: Mutex::new(State::default()),
            work: Condvar::new(),
            capacity,
            job_threads: opts.job_threads.clamp(1, threads),
            quota_percent: opts.cpu_quota_percent.clamp(1, 100),
            thread_bytes: usize::try_from(opts.memory_bytes / threads as u64).unwrap_or(usize::MAX),
            counts: (0..threads).map(|_| ThreadCounts::default()).collect(),
            busy: AtomicUsize::new(0),
            jobs: Mutex::new(BTreeMap::new()),
            failed: Mutex::new(BTreeMap::new()),
        });
        let own = (!opts.cpu_list.is_empty()).then(|| Cpus::of(&opts.cpu_list));
        let started: Vec<JoinHandle<()>> = (0..threads)
            .filter_map(|i| {
                let shared = Arc::clone(&shared);
                std::thread::Builder::new()
                    .name(format!("inference-{i}"))
                    .spawn(move || run(&shared, i, own, node_cpus))
                    .ok()
            })
            .collect();
        if started.is_empty() {
            return None;
        }
        Some(Arc::new(InferencePool { shared, threads: Mutex::new(started) }))
    }

    /// Hands `s` to its queue.
    ///
    /// # Errors
    ///
    /// Gives the job back when its queue is full or the threads stopped.
    pub fn submit(&self, s: Submission) -> Result<(), Refused> {
        let mut st = self.shared.state();
        if st.stop {
            return Err(Refused::Stopped(s));
        }
        let queue = &mut st.queues[s.queue.slot()];
        if queue.len >= self.shared.capacity {
            return Err(Refused::Full(s));
        }
        queue.push(Queued { tenant: s.tenant, model: s.model, job: s.job });
        crate::embed_metrics::set_inference_queue_depth(s.queue, queue.len);
        self.shared.work.notify_all();
        Ok(())
    }

    /// The number of threads.
    #[must_use]
    pub fn threads(&self) -> usize {
        self.shared.counts.len()
    }

    /// The threads running a job or lent to one.
    #[must_use]
    pub fn busy_threads(&self) -> usize {
        self.shared.busy.load(Ordering::Acquire)
    }

    /// The threads waiting for work.
    #[must_use]
    pub fn idle_threads(&self) -> usize {
        self.shared.state().idle.len()
    }

    /// The jobs waiting in `queue`.
    #[must_use]
    pub fn queue_depth(&self, queue: QueueKind) -> usize {
        self.shared.state().queues[queue.slot()].len
    }

    /// The bytes thread `thread` has reserved: 0 at rest.
    #[must_use]
    pub fn memory_in_use(&self, thread: usize) -> u64 {
        self.shared.counts.get(thread).map_or(0, |c| c.memory_in_use.load(Ordering::Acquire))
    }

    /// The jobs of `model` that failed with `why`.
    #[must_use]
    pub fn failed(&self, model: &str, why: JobFailure) -> u64 {
        let failed = self.shared.failed.lock().unwrap_or_else(PoisonError::into_inner);
        failed.get(&(model.to_owned(), why)).copied().unwrap_or(0)
    }

    /// The jobs of `model` from `queue` the threads ran.
    #[must_use]
    pub fn jobs(&self, model: &str, queue: QueueKind) -> u64 {
        let jobs = self.shared.jobs.lock().unwrap_or_else(PoisonError::into_inner);
        jobs.get(&(model.to_owned(), queue)).map_or(0, |j| j.0)
    }
}

impl Drop for InferencePool {
    fn drop(&mut self) {
        self.shared.state().stop = true;
        self.shared.work.notify_all();
        let threads =
            std::mem::take(&mut *self.threads.lock().unwrap_or_else(PoisonError::into_inner));
        for t in threads {
            let _ = t.join();
        }
    }
}

/// The inference threads of this node, set at its start.
static NODE_POOL: OnceLock<Mutex<Option<Arc<InferencePool>>>> = OnceLock::new();

/// Sets the inference threads of this node.
pub fn set_node_pool(pool: Option<Arc<InferencePool>>) {
    *NODE_POOL.get_or_init(|| Mutex::new(None)).lock().unwrap_or_else(PoisonError::into_inner) =
        pool;
}

/// The inference threads of this node, if it runs any.
#[must_use]
pub fn node_pool() -> Option<Arc<InferencePool>> {
    NODE_POOL.get()?.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// The threads of one job: the one that runs it and those lent to it, which take the tasks of each split with it.
pub struct JobThreads {
    owner: std::cell::RefCell<Owner>,
    degree: usize,
}

impl Parallel for JobThreads {
    fn degree_of_parallelism(&self) -> usize {
        self.degree
    }

    fn run(&self, tasks: &mut [&mut (dyn FnMut() + Send)]) {
        match self.owner.try_borrow_mut() {
            Ok(mut owner) => owner.run(tasks),
            // A split inside a task of a split runs on its thread.
            Err(_) => tasks.iter_mut().for_each(|t| t()),
        }
    }
}

/// An inference thread: the jobs of the queues by turns, or the splits of a job it is lent to, until the pool stops.
fn run(shared: &Shared, me: usize, own: Option<Cpus>, node_cpus: Option<Cpus>) {
    // The stop signals are those of the engine's shard 0 (023 FR-031): this thread takes none.
    let _ = teseladb_sys::process::block_stop_signals();
    match own {
        Some(cpus) => {
            let _ = teseladb_sys::process::run_on(&cpus);
        }
        None => {
            if let Some(cpus) = node_cpus.or_else(|| Cpus::of_this_thread().ok()) {
                let _ = teseladb_sys::process::background_thread(&cpus);
            }
        }
    }
    let mut memory = ThreadMemory::new(shared.thread_bytes);
    let mut last = QueueKind::Indexing;
    loop {
        let mut st = shared.state();
        let next = loop {
            if let Some(helper) = st.lent.remove(&me) {
                break Work::Lent(helper);
            }
            if let Some((kind, q)) = Shared::take(&mut st, last) {
                crate::embed_metrics::set_inference_queue_depth(kind, st.queues[kind.slot()].len);
                break Work::Job(kind, q, lend(shared, &mut st, me, kind));
            }
            if st.stop {
                return;
            }
            st.idle.push_back(me);
            st = shared.work.wait(st).unwrap_or_else(PoisonError::into_inner);
            st.idle.retain(|&t| t != me);
        };
        drop(st);
        shared.busy.fetch_add(1, Ordering::AcqRel);
        let began = Instant::now();
        match next {
            Work::Lent(helper) => {
                let mut seen = 0;
                while let Some(split) = helper.help(seen, SPLIT_SPIN) {
                    seen = split;
                }
            }
            Work::Job(kind, q, threads) => {
                last = kind;
                run_job(shared, me, &mut memory, kind, q, threads);
            }
        }
        let worked = began.elapsed();
        shared.counts[me]
            .busy_nanos
            .fetch_add(u64::try_from(worked.as_nanos()).unwrap_or(u64::MAX), Ordering::Relaxed);
        crate::embed_metrics::inference_busy(me, worked);
        shared.busy.fetch_sub(1, Ordering::AcqRel);
        rest(shared.quota_percent, worked);
    }
}

/// What a thread does next.
enum Work {
    Job(QueueKind, Queued, JobThreads),
    Lent(Helper),
}

/// The threads of a job of `kind` that thread `me` starts: up to `--inference-job-threads` of the free ones for a
/// query, the thread alone for indexing.
fn lend(shared: &Shared, st: &mut State, me: usize, kind: QueueKind) -> JobThreads {
    let (owner, helper) = task_board::board();
    let mut degree = 1;
    if kind == QueueKind::Query {
        while degree < shared.job_threads {
            let Some(t) = st.idle.pop_front() else { break };
            if t == me {
                continue;
            }
            st.lent.insert(t, helper.clone());
            degree += 1;
        }
        if degree > 1 {
            shared.work.notify_all();
        }
    }
    JobThreads { owner: std::cell::RefCell::new(owner), degree }
}

/// Runs one job on thread `me` and counts it.
fn run_job(
    shared: &Shared,
    me: usize,
    memory: &mut ThreadMemory,
    kind: QueueKind,
    q: Queued,
    threads: JobThreads,
) {
    let began = Instant::now();
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        let mut run = JobRun { memory: &mut *memory, parallel: &threads };
        (q.job)(&mut run)
    }));
    // The lent threads go back to the pool.
    drop(threads);
    let seconds = began.elapsed().as_secs_f64();
    {
        let mut jobs = shared.jobs.lock().unwrap_or_else(PoisonError::into_inner);
        let j = jobs.entry((q.model.clone(), kind)).or_insert((0, 0.0));
        j.0 += 1;
        j.1 += seconds;
    }
    crate::embed_metrics::inference_job(&q.model, kind, seconds);
    let failure = match outcome {
        Ok(Ok(())) => None,
        Ok(Err(why)) => Some(why),
        Err(_) => {
            crate::embed_models::warn(
                JOB_PANICKED_ID,
                "An inference job panicked; its thread goes on",
                format!("{{\"model\":{:?}}}", q.model),
            );
            None
        }
    };
    if let Some(why) = failure {
        let mut failed = shared.failed.lock().unwrap_or_else(PoisonError::into_inner);
        *failed.entry((q.model.clone(), why)).or_insert(0) += 1;
        crate::embed_metrics::inference_job_failed(&q.model, why);
    }
    // Back at rest: a job that left memory reserved leaves a fresh memory to the next one.
    if !memory.arena().is_idle() {
        *memory = ThreadMemory::new(shared.thread_bytes);
    }
    let in_use = memory.arena().stats().bytes_in_use as u64;
    shared.counts[me].memory_in_use.store(in_use, Ordering::Release);
    crate::embed_metrics::set_inference_memory(me, in_use);
}

/// The rest of a thread that worked `worked` with a quota of `percent` % of a CPU.
fn rest(percent: u32, worked: Duration) {
    if percent >= 100 {
        return;
    }
    let resting = worked.mul_f64(f64::from(100 - percent) / f64::from(percent));
    std::thread::sleep(resting);
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    fn queued(tenant: u32) -> Queued {
        Queued { tenant, model: String::new(), job: Box::new(|_| Ok(())) }
    }

    #[test]
    fn the_tenants_of_a_queue_take_turns() {
        let mut q = TenantQueue::default();
        for t in [1, 1, 1, 2, 3, 3] {
            q.push(queued(t));
        }
        let order: Vec<u32> = std::iter::from_fn(|| q.pop().map(|j| j.tenant)).collect();
        assert_eq!(order, [1, 2, 3, 1, 3, 1]);
        assert_eq!(q.len, 0);
    }

    #[test]
    fn the_cpu_list_may_not_name_a_reactor() {
        assert!(check_cpu_list(&[4, 5], &[0, 1, 2, 3]).is_ok());
        let e = check_cpu_list(&[3, 4], &[0, 1, 2, 3]).unwrap_err();
        assert!(e.contains("(3)"), "{e}");
    }

    #[test]
    fn a_quota_below_a_whole_cpu_rests_in_proportion() {
        let began = Instant::now();
        rest(50, Duration::from_millis(20));
        assert!(began.elapsed() >= Duration::from_millis(20));
        let began = Instant::now();
        rest(100, Duration::from_secs(5));
        assert!(began.elapsed() < Duration::from_secs(1));
    }
}
