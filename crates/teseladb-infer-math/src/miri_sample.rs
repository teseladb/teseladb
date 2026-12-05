//! The cases a test runs under Miri (026 FR-130, T051): the crate's Miri gate (`scripts/miri-infer.sh`) has to finish
//! each stretch within its budget, and a test over a long table of cases runs a fixed sample of them there, the first
//! case and every `stride`-th one after it. A native run keeps every case.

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

#[cfg(test)]
mod tests {
    use super::{runs, sample};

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
