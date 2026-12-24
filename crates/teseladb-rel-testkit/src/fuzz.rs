//! What the fuzzing tests of the relational layer share (027 FR-020): how long to run, how to break a good input, and the
//! pieces that readers of values and of statements treat apart. A test gives its corpus and what must not panic:
//!
//! ```
//! use teseladb_rel_testkit::fuzz;
//! fuzz::run(&["12", "-7e3"], 50, |bytes| {
//!     let _ = std::str::from_utf8(bytes).map(str::parse::<f64>);
//! });
//! ```

use std::time::{Duration, Instant};

use teseladb_types::Rng;

/// Rounds of one seed before the next one.
const ROUNDS_PER_SEED: u64 = 100;
/// The longest run of an opener, to go past any limit of depth.
const MAX_NESTING: usize = 2_000;
/// The longest input a mutation leaves.
const MAX_INPUT: usize = 1 << 16;

const PIECES: &[&str] = &[
    "(",
    ")",
    "{",
    "}",
    "[",
    "]",
    ",",
    ";",
    ":",
    "::",
    "'",
    "\"",
    "\\",
    "$1",
    "$$",
    "$x$",
    "--",
    "/*",
    "*/",
    "E'\\",
    "U&'",
    "NULL",
    "nan",
    "infinity",
    "-infinity",
    "1e400",
    "-0",
    "0x",
    "1_0",
    "9223372036854775808",
    "-2147483649",
    "select ",
    " from ",
    " where ",
    "case when ",
    "within group (",
    "294276-12-31",
    "4714-01-01 bc",
    "24:00:60",
    "é🦀",
    "\u{0}",
    "\u{feff}",
];

/// Openers that nest.
const OPENERS: &[&str] =
    &["(", "[", "{", "{\"a\":", "not ", "- ", "(select ", "case when ", "f(", "/*"];

/// A number below `n`, or 0 when `n` is 0.
fn below(rng: &mut Rng, n: usize) -> usize {
    (rng.next_u64() % n.max(1) as u64) as usize
}

/// A copy of `input` with one to four changes: bytes flipped, cut or repeated, and pieces, other inputs and runs of
/// openers put in.
pub fn mutate(rng: &mut Rng, input: &[u8], corpus: &[&str]) -> Vec<u8> {
    let mut out = input.to_vec();
    for _ in 0..=below(rng, 4) {
        let at = below(rng, out.len() + 1);
        let end = (at + below(rng, 16)).min(out.len());
        match below(rng, 7) {
            0 if at < out.len() => out[at] ^= 1 << below(rng, 8),
            1 => {
                out.drain(at..end);
            }
            2 => {
                let piece = out[at..end].repeat(1 + below(rng, 8));
                out.splice(at..at, piece);
            }
            3 => out.truncate(at),
            4 if !corpus.is_empty() => {
                let other = corpus[below(rng, corpus.len())].as_bytes();
                let from = below(rng, other.len() + 1);
                out.splice(at..end, other[from..].iter().copied());
            }
            5 => {
                let opener = OPENERS[below(rng, OPENERS.len())];
                out.splice(at..at, opener.repeat(below(rng, MAX_NESTING)).into_bytes());
            }
            _ => {
                let piece = PIECES[below(rng, PIECES.len())];
                out.splice(at..end, piece.bytes());
            }
        }
    }
    out.truncate(MAX_INPUT);
    out
}

/// Says the seed of a round that panics.
struct Told(u64);

impl Drop for Told {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("fuzz: run it again with TESELADB_FUZZ_SEED={}", self.0);
        }
    }
}

/// Gives `test` mutations of the corpus and arbitrary bytes. Without `TESELADB_FUZZ_SECS` it runs about `rounds` rounds with
/// fixed seeds; with it, those seconds with seeds that go on. `TESELADB_FUZZ_SEED` runs one seed again.
pub fn run(corpus: &[&str], rounds: u64, mut test: impl FnMut(&[u8])) {
    let number = |name| std::env::var(name).ok().and_then(|v| v.parse::<u64>().ok());
    let one = number("TESELADB_FUZZ_SEED");
    let limit = number("TESELADB_FUZZ_SECS").map(Duration::from_secs);
    let start = Instant::now();
    for seed in one.unwrap_or(1).. {
        let _told = Told(seed);
        let mut rng = Rng::new(seed);
        for _ in 0..ROUNDS_PER_SEED {
            let input = if corpus.is_empty() || below(&mut rng, 16) == 0 {
                (0..below(&mut rng, 200)).map(|_| rng.next_u64() as u8).collect()
            } else {
                let from = corpus[below(&mut rng, corpus.len())];
                mutate(&mut rng, from.as_bytes(), corpus)
            };
            test(&input);
        }
        let done = match limit {
            Some(limit) => start.elapsed() >= limit,
            None => seed.saturating_mul(ROUNDS_PER_SEED) >= rounds,
        };
        if one.is_some() || done {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_seed_gives_the_same_inputs() {
        let inputs = || {
            let mut all = Vec::new();
            let mut rng = Rng::new(7);
            for _ in 0..300 {
                all.push(mutate(&mut rng, b"select 1", &["{1,2}"]));
            }
            all
        };
        let first = inputs();
        assert_eq!(first, inputs());
        assert!(first.iter().any(|i| i.len() > 1000) && first.iter().all(|i| i.len() <= MAX_INPUT));
    }

    #[test]
    fn the_test_is_given_inputs() {
        let mut given = 0;
        run(&["a"], 200, |_| given += 1);
        assert!(given >= 100);
    }
}
