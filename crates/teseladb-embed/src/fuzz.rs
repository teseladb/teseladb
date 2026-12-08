//! The fuzzing targets of the embeddings (026 FR-113): the tokenizers, the four chunkers, the model file's reader, the
//! reader of safetensors, the reader of a provider's responses and the encoding of the derived writes.
//!
//! Each target draws inputs from a generator and from mutations of a seed corpus (the pinned originals of
//! `scripts/embed-weights.sha256` under `.tools/embed/`, and the files the importer writes from them), and gives them to
//! the code under test, which answers with a value or an error and never panics. Besides that, every target checks
//! what the specification asks of it: no input makes the code hold more memory than its input bounds
//! ([`fuzz::assert_bounded`] over this test binary's counting allocator), no step reads past its budget by more than
//! one unit, and no offset falls outside the text.
//!
//! By default a fixed number of inputs from fixed seeds; `TESELADB_FUZZ_SECS=<n>` runs `n` seconds with seeds that
//! change every batch (`scripts/fuzz-embed-24h.sh`), and `TESELADB_FUZZ_SEED` replays one seed.

mod chunk;
mod derived;
mod graph;
mod provider;
mod texts;
mod tokenizer;
mod weights;

use teseladb_sqltest::fuzz;
use teseladb_sqltest::rand::StdRng;

use self::outside::{pinned, run};

teseladb_sqltest::peak_allocator!();

/// One of `seeds` mutated: [`fuzz::damage`] with up to `most` changes and pieces of another seed spliced in.
fn mutated(rng: &mut StdRng, seeds: &[Vec<u8>], most: usize) -> Vec<u8> {
    let base = fuzz::pick(rng, seeds);
    let other = fuzz::pick(rng, seeds);
    fuzz::damage(rng, base, most, other)
}

/// Fails when decoding `input` held more than `per_byte` bytes per byte of it plus `slack`; gives what `f` gave.
fn bounded<R>(input: usize, per_byte: usize, slack: usize, what: &str, f: impl FnOnce() -> R) -> R {
    let (out, peak) = peak_bytes(f);
    fuzz::assert_bounded(peak, input, per_byte, slack, what);
    out
}

/// What the targets take from outside the crate, which its logic never does (principle II): the budget from the
/// environment, the time from the clock and the seeds from the pinned files.
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod outside {
    use std::time::Instant;

    use teseladb_sqltest::fuzz::{self, Budget};
    use teseladb_sqltest::rand::StdRng;

    /// The repository, from the crate's folder.
    const REPOSITORY: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    /// The pinned list of the originals.
    const WEIGHTS_LIST: &str = "scripts/embed-weights.sha256";
    /// Where `scripts/fetch-pinned.sh` leaves them, under the repository.
    const WEIGHTS_DIR: &str = ".tools/embed";
    /// The rounds of each target under Miri, where a few hundred of them did not end in hours.
    const MIRI_ROUNDS: u64 = 4;
    /// The pinned files a target reads under Miri, the smallest of those it asks for.
    const MIRI_PINNED_FILES: usize = 3;

    /// Runs `input` under the budget of the environment, `rounds` times without one.
    pub(super) fn run(first_seed: u64, rounds: u64, input: impl FnMut(&mut StdRng)) {
        // Under Miri the first few rounds, which a native run also checks.
        let rounds = if cfg!(miri) { rounds.min(MIRI_ROUNDS) } else { rounds };
        let budget = Budget::parse(
            std::env::var("TESELADB_FUZZ_SECS").ok().as_deref(),
            std::env::var("TESELADB_FUZZ_SEED").ok().as_deref(),
        );
        let start = Instant::now();
        fuzz::run(budget, first_seed, rounds, || start.elapsed(), input);
    }

    /// The pinned originals whose path ends in `suffix` and that hold at most `most` bytes, smallest first.
    ///
    /// # Panics
    ///
    /// When the list names none, or one of them is not under `.tools/embed/`: fetch them with
    /// `scripts/fetch-pinned.sh scripts/embed-weights.sha256`.
    pub(super) fn pinned(suffix: &str, most: usize) -> Vec<Vec<u8>> {
        let list = std::fs::read_to_string(format!("{REPOSITORY}/{WEIGHTS_LIST}"))
            .expect("the pinned list of the originals");
        let mut paths: Vec<String> = list
            .lines()
            .filter(|line| !line.starts_with('#'))
            .filter_map(|line| line.split_whitespace().nth(1))
            .filter(|path| path.ends_with(suffix))
            .map(|path| format!("{REPOSITORY}/{WEIGHTS_DIR}/{path}"))
            .collect();
        if cfg!(miri) {
            // The interpreter reads and decodes a file of a megabyte for many minutes: the smallest few only.
            let size = |full: &String| std::fs::metadata(full).map_or(0, |m| m.len());
            paths.retain(|full| size(full) <= most as u64);
            paths.sort_by_key(size);
            paths.truncate(MIRI_PINNED_FILES);
        }
        let mut files: Vec<Vec<u8>> = paths
            .into_iter()
            .map(|full| {
                std::fs::read(&full).unwrap_or_else(|e| {
                panic!(
                    "cannot open {full} ({e}); fetch it with scripts/fetch-pinned.sh {WEIGHTS_LIST}"
                )
            })
            })
            .filter(|bytes| bytes.len() <= most)
            .collect();
        assert!(
            !files.is_empty(),
            "the pinned list has no file ending in {suffix} of {most} bytes at most"
        );
        files.sort_by_key(Vec::len);
        files
    }
}
