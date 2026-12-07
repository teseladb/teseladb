//! The cases a test runs under Miri (026 FR-130, T051): the crate's Miri gate (`scripts/miri-infer.sh`) has to finish
//! each stretch within its budget, and a test over a long table of cases runs a fixed sample of them there, the first
//! case and every `stride`-th one after it. A native run keeps every case.

pub(crate) use parallel::walk;

/// Whether case `i` of a table runs: always natively, every `stride`-th case (from the first) under Miri.
pub(crate) fn runs(i: usize, stride: usize) -> bool {
    !cfg!(miri) || i.is_multiple_of(stride)
}

/// The cases of a table that run: all natively, every `stride`-th one under Miri.
pub(crate) fn sample<T>(
    cases: impl IntoIterator<Item = T>,
    stride: usize,
) -> impl Iterator<Item = T> {
    cases.into_iter().enumerate().filter(move |(i, _)| runs(*i, stride)).map(|(_, c)| c)
}

// The whole module is built only for the tests (lib.rs); the mark tells `scripts/check-deps.sh`, which reads each file
// alone, that the threads below belong to the tests.
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod parallel {
    use super::runs;

    /// One walk of a long table of cases in its order, without building the table: [`walk`] gives each thread its
    /// own, and each one runs its share of the cases the sample keeps.
    pub(crate) struct Walk {
        offered: usize,
        stride: usize,
        part: usize,
        parts: usize,
    }

    impl Walk {
        /// Offers the next case of the table: if the sample keeps it and it falls to this thread, `case` runs on the
        /// value `shape` builds.
        pub(crate) fn offer<S>(&mut self, shape: impl FnOnce() -> S, case: impl FnOnce(S)) {
            if runs(self.offered, self.stride) && self.offered % self.parts == self.part {
                case(shape());
            }
            self.offered += 1;
        }
    }

    /// The threads of a walk: those `RUST_TEST_THREADS` gives the test run, else one per core.
    fn threads() -> usize {
        std::env::var("RUST_TEST_THREADS")
            .ok()
            .and_then(|n| n.parse::<usize>().ok())
            .filter(|&n| n > 0)
            .unwrap_or_else(|| std::thread::available_parallelism().map_or(1, |n| n.get()))
    }

    /// Walks a long table with several threads ([`threads`]): `table` offers every case in order to the [`Walk`] it
    /// gets, and each of the threads runs one case in every `threads`; under Miri one thread runs the sample. It
    /// returns the cases the table offered, for the test to check the table's size.
    pub(crate) fn walk(stride: usize, table: impl Fn(&mut Walk) + Sync) -> usize {
        let parts = if cfg!(miri) { 1 } else { threads() };
        let counts: Vec<usize> = std::thread::scope(|scope| {
            let table = &table;
            let threads: Vec<_> = (0..parts)
                .map(|part| {
                    scope.spawn(move || {
                        let mut walk = Walk { offered: 0, stride, part, parts };
                        table(&mut walk);
                        walk.offered
                    })
                })
                .collect();
            // A failed case fails the test with its own message.
            threads
                .into_iter()
                .map(|t| t.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic)))
                .collect()
        });
        counts[0]
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::{runs, sample, walk};

    #[test]
    fn a_walk_runs_every_case_once_natively_and_the_sample_under_miri() {
        // One bit per case that ran, and the number of runs, so that a case run twice shows.
        let (seen, ran) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let offered = walk(4, |w| {
            for i in 0..10 {
                w.offer(
                    || i,
                    |i| {
                        seen.fetch_or(1 << i, Ordering::Relaxed);
                        ran.fetch_add(1, Ordering::Relaxed);
                    },
                );
            }
        });
        assert_eq!(offered, 10);
        let want: usize = if cfg!(miri) { 0b1_0001_0001 } else { (1 << 10) - 1 };
        assert_eq!(seen.into_inner(), want);
        assert_eq!(ran.into_inner(), want.count_ones() as usize);
    }

    #[test]
    fn a_native_run_keeps_every_case_and_miri_the_first_of_each_stride() {
        let kept: Vec<usize> = sample(0..10, 4).collect();
        if cfg!(miri) {
            assert_eq!(kept, [0, 4, 8]);
        } else {
            assert_eq!(kept, (0..10).collect::<Vec<_>>());
        }
        assert!(runs(0, 7));
    }
}
