//! The fold threads of a node (012 FR-037): threads that are no shard, where the parts of
//! aggregations are folded away from the cores.
//!
//! A part of an aggregation folded on its range's core holds the core's thread for the time of
//! each of its steps, and the messages of the writes and the commands of the connections on that
//! thread wait behind it (one-node load n5g: the cores' loops spent 652 s of CPU against 269 s of
//! the connections' commands, and made 97 % of the time past the task quota). A fold thread reads
//! the range from the view its core published, as a connection's thread does, with a backend of
//! its own. It runs with the idle policy of the system's scheduler on any CPU of the node: it
//! takes the CPU the shards leave, and a shard that wakes takes its CPU back. The node's CPUs
//! are those it was given, not every CPU of its container: a node started on eight of twelve
//! does not fold on the other four.
//!
//! The pieces of the SQL statements' fragments go to these threads too when the node has them (025 FR-045,
//! `sql_host`): a fold thread reads a piece from the view at the fragment's mark, in batches of 8,192 rows (FR-029),
//! and sends its rows, encoded for the fragment's exchange, to the fragment's shard, which copies them (FR-036).

use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;

use teseladb_sys::process::Cpus;

use crate::backend::{NodeHandle, ServerBackend};

/// The variable that sets how many fold threads a node starts, for a diagnosis run. Without it
/// a node starts none and every part folds on its range's core: a scan off its core cannot ask
/// the memtables for their summaries, so it reads its whole interval where the core's reads
/// only the spans that may hold a match (004 FR-039). On the one-node load (runs n7c and n7)
/// the fold threads passed over 1.6 million blocks where the cores passed over 31.9 million,
/// and an aggregation by a filter took 12.2 ms where it took 10.7.
pub const FOLD_THREADS_ENV: &str = "TESELADB_FOLD_THREADS";

/// The pieces of an aggregation's ranges for each reactor of the node (012 FR-039): with eight
/// reactors, the sixteen pieces of the series of 002 that decided the fold in pieces (s3 to s5).
pub const PIECES_A_REACTOR: usize = 2;

/// The variable that says in how many pieces the ranges of an aggregation with a filter are
/// folded as tasks of the node's reactors, each reading its range's published view (012 FR-039),
/// for a diagnosis run; with `0` each range folds on its core.
pub const FOLD_PIECES_ENV: &str = "TESELADB_FOLD_PIECES";

/// The variable that sends the spans of an index scan's documents (010 FR-034) to the reactors
/// too, with the value `1`, on a node that folds in pieces, for a diagnosis run. Without it a
/// span stays whole on its core, with the document operations. With a collection over two
/// partitions a core took 2.3 ms for each span, and 6.9 ms with one, where it takes 0.4 ms with
/// eight (runs n10p2, n10p1 and n10c), and the core's other requests waited behind it.
pub const FOLD_SPANS_ENV: &str = "TESELADB_FOLD_SPANS";

/// Whether `env`, the value of [`FOLD_SPANS_ENV`], sends the spans of an index scan to the
/// reactors.
#[must_use]
pub fn fold_spans(env: Option<&str>) -> bool {
    env.map(str::trim) == Some("1")
}

/// The pieces of an aggregation's ranges on a node of `reactors` reactors: [`PIECES_A_REACTOR`]
/// for each, [`MOST_FOLD_THREADS`] at the most, or the whole number up to that which `env`, the
/// value of [`FOLD_PIECES_ENV`], gives. With `0`, none.
#[must_use]
pub fn fold_pieces(env: Option<&str>, reactors: usize) -> usize {
    let own = PIECES_A_REACTOR.saturating_mul(reactors).min(MOST_FOLD_THREADS);
    env.and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|n| *n <= MOST_FOLD_THREADS)
        .unwrap_or(own)
}

/// The most fold threads [`FOLD_THREADS_ENV`] may ask for.
const MOST_FOLD_THREADS: usize = 64;

/// The fold threads of a node: none, or the whole number up to [`MOST_FOLD_THREADS`] that `env`,
/// the value of [`FOLD_THREADS_ENV`], gives.
#[must_use]
pub fn fold_threads(env: Option<&str>) -> usize {
    env.and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|n| *n <= MOST_FOLD_THREADS)
        .unwrap_or(0)
}

/// What a fold thread runs, with the thread's own backend.
pub type FoldJob = Box<dyn FnOnce(&mut ServerBackend) + Send>;

/// The fold threads of a node. They stop when the last holder lets go of it.
pub struct FoldPool {
    /// Where the jobs go; `None` once the threads were told to stop.
    jobs: Mutex<Option<Sender<FoldJob>>>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

impl std::fmt::Debug for FoldPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FoldPool").finish()
    }
}

impl FoldPool {
    /// Starts `threads` fold threads over the node of `h` on `cpus`, each with a backend of its
    /// own whose random numbers start at `seed`; `None` for no thread, or when the system
    /// starts none. Without `cpus` they run where the thread that starts them may.
    #[must_use]
    pub fn start(
        h: &NodeHandle,
        threads: usize,
        seed: u64,
        cpus: Option<Cpus>,
    ) -> Option<Arc<FoldPool>> {
        if threads == 0 {
            return None;
        }
        let (tx, rx) = mpsc::channel::<FoldJob>();
        let rx = Arc::new(Mutex::new(rx));
        let started: Vec<JoinHandle<()>> = (0..threads)
            .filter_map(|i| {
                // The threads' handle holds no pool: they are the pool.
                let h = NodeHandle { folds: None, ..h.clone() };
                let (rx, seed) = (Arc::clone(&rx), seed.wrapping_add(i as u64));
                std::thread::Builder::new()
                    .name(format!("fold-{i}"))
                    .spawn(move || run(h, seed, cpus.as_ref(), &rx))
                    .ok()
            })
            .collect();
        if started.is_empty() {
            return None;
        }
        Some(Arc::new(FoldPool { jobs: Mutex::new(Some(tx)), threads: Mutex::new(started) }))
    }

    /// Hands `job` to a fold thread.
    ///
    /// # Errors
    ///
    /// Gives the job back when the threads stopped.
    pub fn submit(&self, job: FoldJob) -> Result<(), FoldJob> {
        let jobs = self.jobs.lock().unwrap_or_else(PoisonError::into_inner);
        match jobs.as_ref() {
            Some(tx) => tx.send(job).map_err(|e| e.0),
            None => Err(job),
        }
    }
}

impl Drop for FoldPool {
    fn drop(&mut self) {
        // Without a sender the threads end once they ran the jobs already handed.
        self.jobs.lock().unwrap_or_else(PoisonError::into_inner).take();
        let threads =
            std::mem::take(&mut *self.threads.lock().unwrap_or_else(PoisonError::into_inner));
        for t in threads {
            let _ = t.join();
        }
    }
}

/// A fold thread: the jobs of `jobs` one after the other until their sender goes.
fn run(h: NodeHandle, seed: u64, cpus: Option<&Cpus>, jobs: &Mutex<Receiver<FoldJob>>) {
    // The stop signals are those of the engine's shard 0 (023 FR-031): this thread takes none,
    // whatever the thread that started it does.
    let _ = teseladb_sys::process::block_stop_signals();
    // A thread the system does not take to the background still folds, with the policy of the
    // thread that started it.
    let own = cpus.copied().or_else(|| Cpus::of_this_thread().ok());
    if let Some(cpus) = own {
        let _ = teseladb_sys::process::background_thread(&cpus);
    }
    let mut backend = ServerBackend::new(h, seed);
    loop {
        // One thread waits for the next job with the lock; the others wait for the lock.
        let next = jobs.lock().unwrap_or_else(PoisonError::into_inner).recv();
        let Ok(job) = next else { return };
        job(&mut backend);
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_node_has_no_fold_threads_unless_a_run_says_how_many() {
        assert_eq!(fold_threads(None), 0);
        assert_eq!(fold_threads(Some(" 3 ")), 3);
        assert_eq!(fold_threads(Some("0")), 0);
        assert_eq!(fold_threads(Some("64")), MOST_FOLD_THREADS);
        // What is no whole number in its bounds starts none.
        for bad in ["x", "-1", "65", ""] {
            assert_eq!(fold_threads(Some(bad)), 0, "{bad}");
        }
    }

    #[test]
    fn the_ranges_of_an_aggregation_fold_in_two_pieces_a_reactor_unless_a_run_says() {
        assert!(!fold_spans(None) && !fold_spans(Some("0")) && !fold_spans(Some("")));
        assert!(fold_spans(Some(" 1 ")));
        assert_eq!(fold_pieces(None, 8), 16);
        assert_eq!(fold_pieces(None, 2), 4);
        assert_eq!(fold_pieces(None, 1), 2);
        // No more than the most a run may ask for.
        assert_eq!(fold_pieces(None, 100), 64);
        assert_eq!(fold_pieces(Some(" 8 "), 8), 8);
        assert_eq!(fold_pieces(Some("64"), 2), 64);
        // With 0 each range folds on its core.
        assert_eq!(fold_pieces(Some("0"), 8), 0);
        // What is no number of pieces leaves the node's own.
        assert_eq!(fold_pieces(Some("65"), 8), 16);
        assert_eq!(fold_pieces(Some("many"), 8), 16);
    }
}
