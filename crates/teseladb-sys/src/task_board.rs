//! The split of one job's tasks over threads that already run (026 FR-124): the thread that runs the job publishes
//! the tasks of each split on a board, takes them one by one with the threads lent to the job, and returns once every
//! task is done and no lent thread still reads the board. The tasks borrow the job's data (`&mut dyn FnMut`), which a
//! thread that runs for the whole life of the node cannot take with `std` alone: the board hands the borrow over and
//! guarantees, by waiting, that it ends before [`Owner::run`] returns.
//!
//! A lent thread waits for the next split actively for a bounded time ([`Helper::help`]) and then blocks, so that a
//! job's splits follow each other without waking threads, and threads lent to nothing take no CPU.

use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// A task of a split.
type Task<'a> = &'a mut (dyn FnMut() + Send);

/// The tasks of the split being run, their borrow erased while [`Owner::run`] waits for it.
#[derive(Clone, Copy)]
struct Published {
    tasks: *mut Task<'static>,
    len: usize,
}

// SAFETY: the pointer names tasks that are `Send`; a thread reads it only while it is counted in `State::inside`,
// and the owner does not return from `run`, which keeps the tasks borrowed, until no thread is counted.
unsafe impl Send for Published {}

#[derive(Default)]
struct State {
    /// The split being run, if any.
    published: Option<Published>,
    /// The lent threads that read the split.
    inside: usize,
    /// No more splits: the job ended.
    closed: bool,
}

struct Board {
    state: Mutex<State>,
    /// A new split was published, or the board closed.
    news: Condvar,
    /// A split's last task ended, or a lent thread left the split.
    left: Condvar,
    /// The number of the split being run, 0 before the first.
    generation: AtomicU64,
    next: AtomicUsize,
    done: AtomicUsize,
    panicked: AtomicBool,
}

impl Board {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes the tasks of `split` one by one until none is left.
    fn work(&self, split: Published) {
        loop {
            let i = self.next.fetch_add(1, Ordering::AcqRel);
            if i >= split.len {
                return;
            }
            // SAFETY: `i` is below the length of the published tasks, and the counter hands each index to one thread
            // only, so this is the one reference to that task; the owner keeps the tasks borrowed until every task is
            // done and no thread reads the split.
            let task: &mut Task<'static> = unsafe { &mut *split.tasks.add(i) };
            if catch_unwind(AssertUnwindSafe(&mut *task)).is_err() {
                self.panicked.store(true, Ordering::Release);
            }
            if self.done.fetch_add(1, Ordering::AcqRel) + 1 == split.len {
                let _guard = self.state();
                self.left.notify_all();
            }
        }
    }
}

/// The side of the thread that runs the job: one per board.
pub struct Owner {
    board: Arc<Board>,
}

/// The side of a thread lent to the job.
#[derive(Clone)]
pub struct Helper {
    board: Arc<Board>,
}

/// A new board, with its owner and the side its lent threads take.
#[must_use]
pub fn board() -> (Owner, Helper) {
    let board = Arc::new(Board {
        state: Mutex::new(State::default()),
        news: Condvar::new(),
        left: Condvar::new(),
        generation: AtomicU64::new(0),
        next: AtomicUsize::new(0),
        done: AtomicUsize::new(0),
        panicked: AtomicBool::new(false),
    });
    (Owner { board: Arc::clone(&board) }, Helper { board })
}

impl Owner {
    /// Runs every task once, on this thread and on the lent threads that come, and returns when all are done. A task
    /// that panics on a lent thread panics here once the others are done.
    pub fn run(&mut self, tasks: &mut [&mut (dyn FnMut() + Send)]) {
        let len = tasks.len();
        if len == 0 {
            return;
        }
        let b = &*self.board;
        b.next.store(0, Ordering::Release);
        b.done.store(0, Ordering::Release);
        b.panicked.store(false, Ordering::Release);
        let split = Published { tasks: tasks.as_mut_ptr().cast::<Task<'static>>(), len };
        {
            let mut st = b.state();
            st.published = Some(split);
            b.generation.fetch_add(1, Ordering::AcqRel);
            b.news.notify_all();
        }
        b.work(split);
        let mut st = b.state();
        while b.done.load(Ordering::Acquire) < len {
            st = b.left.wait(st).unwrap_or_else(PoisonError::into_inner);
        }
        st.published = None;
        while st.inside > 0 {
            st = b.left.wait(st).unwrap_or_else(PoisonError::into_inner);
        }
        drop(st);
        if b.panicked.swap(false, Ordering::AcqRel) {
            resume_unwind(Box::new("a task of the split panicked"));
        }
    }

    /// Ends the job: its lent threads stop waiting for splits.
    pub fn close(&self) {
        let mut st = self.board.state();
        st.closed = true;
        self.board.news.notify_all();
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        self.close();
    }
}

impl Helper {
    /// Waits for the next split after `seen`, actively for `spin` and then blocked, and takes its tasks with the
    /// owner. Returns the number of the split it took, or `None` once the job ended.
    pub fn help(&self, seen: u64, spin: Duration) -> Option<u64> {
        let b = &*self.board;
        let began = Instant::now();
        while b.generation.load(Ordering::Acquire) == seen && began.elapsed() < spin {
            if b.state.try_lock().is_ok_and(|st| st.closed) {
                return None;
            }
            std::hint::spin_loop();
        }
        let mut st = b.state();
        loop {
            if st.closed {
                return None;
            }
            let generation = b.generation.load(Ordering::Acquire);
            if generation != seen {
                let Some(split) = st.published else { return Some(generation) };
                st.inside += 1;
                drop(st);
                b.work(split);
                let mut st = b.state();
                st.inside -= 1;
                b.left.notify_all();
                return Some(generation);
            }
            st = b.news.wait(st).unwrap_or_else(PoisonError::into_inner);
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use super::board;

    /// Lends `threads` threads to the board until it closes, and gives how many splits each took part in.
    fn lend(helper: &super::Helper, threads: usize) -> Vec<std::thread::JoinHandle<usize>> {
        (0..threads)
            .map(|_| {
                let h = helper.clone();
                std::thread::spawn(move || {
                    let (mut seen, mut splits) = (0, 0);
                    while let Some(g) = h.help(seen, Duration::from_micros(200)) {
                        seen = g;
                        splits += 1;
                    }
                    splits
                })
            })
            .collect()
    }

    #[test]
    fn every_task_runs_once_over_the_owner_and_its_lent_threads() {
        let (mut owner, helper) = board();
        let lent = lend(&helper, 3);
        let mut out = vec![0usize; 64];
        for round in 1..=20 {
            let mut parts: Vec<Box<dyn FnMut() + Send + '_>> = out
                .chunks_mut(4)
                .map(|chunk| {
                    Box::new(move || chunk.iter_mut().for_each(|v| *v += round))
                        as Box<dyn FnMut() + Send>
                })
                .collect();
            let mut tasks: Vec<&mut (dyn FnMut() + Send)> =
                parts.iter_mut().map(|b| &mut **b as &mut (dyn FnMut() + Send)).collect();
            owner.run(&mut tasks);
        }
        assert!(out.iter().all(|&v| v == (1..=20).sum::<usize>()), "{out:?}");
        owner.close();
        for t in lent {
            t.join().expect("a lent thread");
        }
    }

    #[test]
    fn a_split_runs_on_several_threads() {
        let (mut owner, helper) = board();
        let lent = lend(&helper, 2);
        let threads = std::sync::Mutex::new(std::collections::HashSet::new());
        let busy = AtomicUsize::new(0);
        let mut parts: Vec<Box<dyn FnMut() + Send + '_>> = (0..32)
            .map(|_| {
                Box::new(|| {
                    busy.fetch_add(1, Ordering::Relaxed);
                    std::thread::sleep(Duration::from_millis(2));
                    threads.lock().unwrap().insert(std::thread::current().id());
                }) as Box<dyn FnMut() + Send>
            })
            .collect();
        let mut tasks: Vec<&mut (dyn FnMut() + Send)> =
            parts.iter_mut().map(|b| &mut **b as &mut (dyn FnMut() + Send)).collect();
        owner.run(&mut tasks);
        drop(tasks);
        drop(parts);
        assert_eq!(busy.load(Ordering::Relaxed), 32);
        assert!(threads.lock().unwrap().len() > 1, "the lent threads took tasks");
        drop(owner);
        let splits: usize = lent.into_iter().map(|t| t.join().expect("a lent thread")).sum();
        assert!(splits >= 1);
    }

    #[test]
    fn a_task_that_panics_on_a_lent_thread_panics_in_the_owner_after_the_others() {
        let (mut owner, helper) = board();
        let lent = lend(&helper, 2);
        let done = AtomicUsize::new(0);
        let mut parts: Vec<Box<dyn FnMut() + Send + '_>> = (0..16)
            .map(|i| {
                let done = &done;
                Box::new(move || {
                    std::thread::sleep(Duration::from_millis(1));
                    assert!(i != 7, "task 7");
                    done.fetch_add(1, Ordering::Relaxed);
                }) as Box<dyn FnMut() + Send>
            })
            .collect();
        let mut tasks: Vec<&mut (dyn FnMut() + Send)> =
            parts.iter_mut().map(|b| &mut **b as &mut (dyn FnMut() + Send)).collect();
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| owner.run(&mut tasks)));
        assert!(r.is_err());
        assert_eq!(done.load(Ordering::Relaxed), 15, "the other tasks ran");
        drop(owner);
        for t in lent {
            t.join().expect("a lent thread");
        }
    }

    #[test]
    fn a_lent_thread_of_a_closed_board_stops_waiting() {
        let (owner, helper) = board();
        let lent = lend(&helper, 1);
        std::thread::sleep(Duration::from_millis(5));
        drop(owner);
        assert_eq!(lent.into_iter().map(|t| t.join().unwrap()).sum::<usize>(), 0);
    }
}
