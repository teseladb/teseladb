//! The blocks of a split whose units write stretches of one output scattered through it (026 T280, FR-124), as the
//! original's tasks write through one pointer: each unit names the stretch it writes, the stretches are cut out of
//! the output in the order of their places, and each block gets those of its units, so the blocks write in place and
//! at once without sharing an element.

use teseladb_infer::exec::Parallel;

/// A stretch one unit writes: its block, a key the work reads it by, its first element and its length.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Span {
    pub(crate) block: usize,
    pub(crate) key: usize,
    pub(crate) start: usize,
    pub(crate) len: usize,
}

/// Runs `f` on every span of `spans` with its stretch of `out`, the spans of one block in turn and the blocks at once
/// on the job's threads; one block runs on the calling thread. The first error in the order of the blocks.
///
/// # Panics
///
/// If two spans overlap or a span ends past `out`.
pub(crate) fn run_spans<E: Send, R: Send>(
    parallel: &dyn Parallel,
    out: &mut [E],
    mut spans: Vec<Span>,
    blocks: usize,
    f: &(dyn Fn(usize, &mut [E]) -> Result<(), R> + Sync),
) -> Result<(), R> {
    spans.sort_unstable_by_key(|span| span.start);
    let mut owned: Vec<Vec<(usize, &mut [E])>> = (0..blocks).map(|_| Vec::new()).collect();
    let (mut rest, mut at) = (out, 0usize);
    for span in spans {
        let (_, tail) = std::mem::take(&mut rest).split_at_mut(span.start - at);
        let (mine, tail) = tail.split_at_mut(span.len);
        rest = tail;
        at = span.start + span.len;
        owned[span.block].push((span.key, mine));
    }
    let mut results: Vec<Result<(), R>> = owned.iter().map(|_| Ok(())).collect();
    {
        let mut tasks: Vec<_> = owned
            .into_iter()
            .zip(results.iter_mut())
            .map(|(mut list, result)| {
                move || {
                    list.sort_unstable_by_key(|(key, _)| *key);
                    *result = list.iter_mut().try_for_each(|(key, stretch)| f(*key, stretch));
                }
            })
            .collect();
        if tasks.len() <= 1 {
            tasks.iter_mut().for_each(|task| task());
        } else {
            let mut refs: Vec<&mut (dyn FnMut() + Send)> =
                tasks.iter_mut().map(|t| t as &mut (dyn FnMut() + Send)).collect();
            parallel.run(&mut refs);
        }
    }
    results.into_iter().collect()
}

/// The spans of units `0..` cut into `ranges`, unit `i` writing `len` elements from `start(i)` with `i` as its key.
pub(crate) fn unit_spans(
    ranges: &[std::ops::Range<usize>],
    len: usize,
    start: impl Fn(usize) -> usize,
) -> Vec<Span> {
    ranges
        .iter()
        .enumerate()
        .flat_map(|(block, units)| units.clone().map(move |key| (block, key)))
        .map(|(block, key)| Span { block, key, start: start(key), len })
        .collect()
}
