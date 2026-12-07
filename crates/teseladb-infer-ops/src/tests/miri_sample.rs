//! The cases a kernel test runs under Miri (026 FR-130, T051): the executor's Miri gate (`scripts/miri-infer.sh`) has
//! to finish each stretch within its budget, and every node a test runs costs a lookup of its kernel and a run that
//! the interpreter takes long over. So a test over a table of cases, a loop over the original's sizes or a sweep of
//! kernels runs a fixed sample of them under Miri: the first case and every `stride`-th one after it, and with
//! [`Sample::small`] only among the cases of few elements. A case of the original over a large tensor, alone in its
//! test, runs on the smaller size of [`size`] there. A native run keeps every case and every size, and a [`Sample`]
//! counts the cases its table offers in both runs, so that the test checks the size of its table.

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

/// A size of the original natively, `miri` under Miri: a large tensor the interpreter would take minutes over.
pub(crate) fn size(native: usize, miri: usize) -> usize {
    if cfg!(miri) { miri } else { native }
}

/// The cases of a test sized for Miri: `native` and `miri` in a native run, which so checks the Miri case too, and
/// `miri` alone under Miri.
pub(crate) fn both<T>(native: T, miri: T) -> Vec<T> {
    if cfg!(miri) { vec![miri] } else { vec![native, miri] }
}

/// The walk of a table of cases built by loops: each case asks whether it runs, and the walk counts them all.
pub(crate) struct Sample {
    stride: usize,
    max_elements: usize,
    offered: usize,
    small: usize,
}

impl Sample {
    /// A walk that runs every `stride`-th case under Miri.
    pub(crate) fn new(stride: usize) -> Sample {
        Sample::small(stride, usize::MAX)
    }

    /// A walk that runs, under Miri, every `stride`-th case of those of at most `max_elements` elements.
    pub(crate) fn small(stride: usize, max_elements: usize) -> Sample {
        Sample { stride, max_elements, offered: 0, small: 0 }
    }

    /// Whether the next case of the table, of `elements` elements, runs; it is counted either way.
    pub(crate) fn runs(&mut self, elements: usize) -> bool {
        self.offered += 1;
        if !cfg!(miri) {
            return true;
        }
        if elements > self.max_elements {
            return false;
        }
        self.small += 1;
        (self.small - 1).is_multiple_of(self.stride)
    }

    /// Whether the next case runs, a case whose size does not matter to the sample.
    pub(crate) fn next(&mut self) -> bool {
        self.runs(0)
    }

    /// The cases the table offered, those that ran and those the sample left out.
    pub(crate) fn offered(&self) -> usize {
        self.offered
    }
}

#[test]
fn a_native_run_keeps_every_case_and_miri_the_first_of_each_stride() {
    let kept: Vec<usize> = sample(0..10, 4).collect();
    let mut walk = Sample::new(4);
    let walked: Vec<usize> = (0..10).filter(|_| walk.next()).collect();
    if cfg!(miri) {
        assert_eq!(kept, [0, 4, 8]);
    } else {
        assert_eq!(kept, (0..10).collect::<Vec<_>>());
    }
    assert_eq!(walked, kept);
    assert_eq!(walk.offered(), 10);
    assert!(runs(0, 7));
}

#[test]
fn a_small_walk_samples_the_small_cases_under_miri_and_keeps_every_case_natively() {
    let mut walk = Sample::small(2, 10);
    let sizes = [1, 100, 2, 3, 200, 4, 5];
    let kept: Vec<usize> = sizes.into_iter().filter(|&n| walk.runs(n)).collect();
    if cfg!(miri) {
        assert_eq!(kept, [1, 3, 5]);
        assert_eq!(size(1000, 10), 10);
        assert_eq!(both(1000, 10), [10]);
    } else {
        assert_eq!(kept, sizes);
        assert_eq!(size(1000, 10), 1000);
        assert_eq!(both(1000, 10), [1000, 10]);
    }
    assert_eq!(walk.offered(), sizes.len());
}
