//! The inference threads of a node (026 FR-082, FR-124): the stub the tests of T315 compile against.

use std::sync::Arc;

use teseladb_embed::encoder::job::ThreadMemory;
use teseladb_infer::exec::Parallel;
use teseladb_sys::process::Cpus;
use teseladb_wire::error::{CommandError, EMBEDDING_INFERENCE_UNAVAILABLE};

/// The most inference threads a node starts.
pub const MOST_THREADS: usize = 256;

/// The two queues between the reactors and the threads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum QueueKind {
    /// The queries.
    Query,
    /// The indexing.
    Indexing,
}

/// Why a job failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum JobFailure {
    /// Out of its thread's memory.
    Memory,
}

/// What a job runs with.
pub struct JobRun<'a> {
    /// The thread's memory.
    pub memory: &'a mut ThreadMemory,
    /// The threads of the job.
    pub parallel: &'a dyn Parallel,
}

/// A job.
pub type InferJob = Box<dyn for<'a> FnOnce(&mut JobRun<'a>) -> Result<(), JobFailure> + Send>;

/// A job for a queue.
pub struct Submission {
    /// Its queue.
    pub queue: QueueKind,
    /// Its tenant.
    pub tenant: u32,
    /// Its model.
    pub model: String,
    /// The job.
    pub job: InferJob,
}

/// A job the pool did not take.
pub enum Refused {
    /// Its queue is full.
    Full(Submission),
}

/// The options.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PoolOpts {
    /// Threads.
    pub threads: usize,
    /// CPUs.
    pub cpu_list: Vec<usize>,
    /// Quota.
    pub cpu_quota_percent: u32,
    /// Memory.
    pub memory_bytes: u64,
    /// Threads of a query job.
    pub job_threads: usize,
    /// Jobs a queue holds.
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
            queue_jobs: 64,
        }
    }
}

/// The pool.
pub struct InferencePool;

impl InferencePool {
    /// Starts it.
    #[must_use]
    pub fn start(_opts: &PoolOpts, _cpus: Option<Cpus>) -> Option<Arc<InferencePool>> {
        None
    }

    /// Takes a job.
    ///
    /// # Errors
    ///
    /// The job back.
    pub fn submit(&self, s: Submission) -> Result<(), Refused> {
        Err(Refused::Full(s))
    }

    /// Threads.
    #[must_use]
    pub fn threads(&self) -> usize {
        0
    }

    /// Idle threads.
    #[must_use]
    pub fn idle_threads(&self) -> usize {
        0
    }

    /// Busy threads.
    #[must_use]
    pub fn busy_threads(&self) -> usize {
        0
    }

    /// Depth of a queue.
    #[must_use]
    pub fn queue_depth(&self, _q: QueueKind) -> usize {
        0
    }

    /// Memory in use of a thread.
    #[must_use]
    pub fn memory_in_use(&self, _thread: usize) -> u64 {
        0
    }

    /// Failed jobs.
    #[must_use]
    pub fn failed(&self, _model: &str, _why: JobFailure) -> u64 {
        0
    }

    /// Jobs run.
    #[must_use]
    pub fn jobs(&self, _model: &str, _queue: QueueKind) -> u64 {
        0
    }
}

/// The error of a refused job.
#[must_use]
pub fn refusal(_r: &Refused) -> CommandError {
    CommandError::new(EMBEDDING_INFERENCE_UNAVAILABLE, String::new())
}

/// Checks the inference CPU list.
///
/// # Errors
///
/// Never yet.
pub fn check_cpu_list(_list: &[usize], _reactors: &[usize]) -> Result<(), String> {
    Ok(())
}

/// Sets the node's pool.
pub fn set_node_pool(_pool: Option<Arc<InferencePool>>) {}
