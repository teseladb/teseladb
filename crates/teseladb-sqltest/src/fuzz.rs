//! The loop of the fuzzing targets of the native SQL (025 FR-092, SC-014) and the mutations they share.
//!
//! A target is a test that draws inputs from a generator and gives them to a decoder, which must answer with a
//! value or an error and never panic. Without a budget the target runs a fixed number of inputs from fixed seeds,
//! the same on every run; with a budget of seconds it runs until they are spent, with a new seed for every batch of
//! inputs (the 24-hour runs of `scripts/fuzz-sql-24h.sh`); with a seed to replay it runs that seed's batch alone.
//! The test reads the budget and the seed from its environment and the time from its clock: this crate reads
//! neither. A failing input names the seed of its batch on the standard error, and that seed replays it.

use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::time::Duration;

use crate::rand::StdRng;

/// Inputs drawn from one seed.
pub const BATCH: u64 = 100;

/// The step between the seeds of a timed run: the golden ratio's, so that no seed comes twice.
const SEED_STEP: u64 = 0x9e37_79b9_7f4a_7c15;

/// The lengths a length field is rewritten with: none, one, the largest and the largest signed.
const LENGTHS: [u32; 5] = [0, 1, 8, 0x7fff_ffff, 0xffff_ffff];

/// How long a target runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Budget {
    /// Seconds to run, with seeds that change; `None` runs the target's fixed number of inputs.
    pub secs: Option<u64>,
    /// The one seed whose batch runs again.
    pub replay: Option<u64>,
}

impl Budget {
    /// The budget from the texts the test read for the seconds and for the seed: a text that is not a number is
    /// as if it were not given.
    pub fn parse(secs: Option<&str>, replay: Option<&str>) -> Budget {
        let number = |text: Option<&str>| text.and_then(|t| t.trim().parse().ok());
        Budget { secs: number(secs), replay: number(replay) }
    }
}

/// Runs a target and gives the number of inputs run. `input` draws one input from the generator and gives it to
/// the decoder; `rounds` is the number of inputs without a budget, in batches of [`BATCH`] (fewer when `rounds` is
/// smaller, as under Miri; a budget of seconds and a replay always run whole batches); `elapsed` is the time since the target started, asked after each batch.
///
/// # Panics
///
/// With the failure of the input that failed, after naming its seed.
pub fn run(
    budget: Budget,
    first_seed: u64,
    rounds: u64,
    elapsed: impl Fn() -> Duration,
    mut input: impl FnMut(&mut StdRng),
) -> u64 {
    // A timed run and a replay draw whole batches: `rounds` bounds only the fixed run. A replayed batch of a fixed
    // run smaller than a batch draws the same first inputs and then more from the same seed.
    let batch = if budget.secs.is_some() || budget.replay.is_some() {
        BATCH
    } else {
        rounds.clamp(1, BATCH)
    };
    let mut seed = budget.replay.unwrap_or(first_seed);
    let mut done = 0u64;
    loop {
        let mut rng = StdRng::seed_from_u64(seed);
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            for _ in 0..batch {
                input(&mut rng);
            }
        }));
        if let Err(cause) = outcome {
            eprintln!("fuzz: an input drawn from seed {seed} failed; that seed replays it");
            resume_unwind(cause);
        }
        done += batch;
        if budget.replay.is_some() {
            break;
        }
        match budget.secs {
            Some(secs) if elapsed() < Duration::from_secs(secs) => {
                seed = seed.wrapping_add(SEED_STEP);
            }
            Some(_) => break,
            None if done < rounds => seed = seed.wrapping_add(1),
            None => break,
        }
    }
    eprintln!("fuzz: {done} inputs in {:?}", elapsed());
    done
}

/// One of `items`, each as likely as another.
///
/// # Panics
///
/// When `items` is empty.
pub fn pick<'a, T>(rng: &mut StdRng, items: &'a [T]) -> &'a T {
    &items[rng.random_range(0..items.len())]
}

/// Bytes drawn at random, fewer than `most`.
pub fn random_bytes(rng: &mut StdRng, most: usize) -> Vec<u8> {
    if most == 0 {
        return Vec::new();
    }
    let mut bytes = vec![0u8; rng.random_range(0..most)];
    rng.fill_bytes(&mut bytes);
    bytes
}

/// `bytes` with one to `most` changes: a bit flipped, a byte rewritten (0, 0xFF or any), a byte inserted (0 or
/// any) or removed, a cut, a field of four bytes rewritten as a length (none, one, eight or the largest, in either order
/// of bytes), or a piece of `other` (another valid input) spliced in.
pub fn damage(rng: &mut StdRng, bytes: &[u8], most: usize, other: &[u8]) -> Vec<u8> {
    let mut out = bytes.to_vec();
    for _ in 0..rng.random_range(1..=most.max(1)) {
        let len = out.len();
        match rng.random_range(0..8u8) {
            0 if len > 0 => {
                let at = rng.random_range(0..len);
                out[at] ^= 1 << rng.random_range(0..8u32);
            }
            1 if len > 0 => {
                let at = rng.random_range(0..len);
                let any: u8 = rng.random();
                out[at] = *pick(rng, &[0x00, 0xFF, any]);
            }
            2 => {
                let at = rng.random_range(0..=len);
                out.insert(at, 0);
            }
            3 if len > 0 => {
                out.remove(rng.random_range(0..len));
            }
            4 if len > 0 => out.truncate(rng.random_range(0..len)),
            5 if len >= 4 => {
                let at = rng.random_range(0..=len - 4);
                let value = *pick(rng, &LENGTHS);
                let field =
                    if rng.random_bool(0.5) { value.to_le_bytes() } else { value.to_be_bytes() };
                out[at..at + 4].copy_from_slice(&field);
            }
            6 if !other.is_empty() => {
                let from = rng.random_range(0..other.len());
                let to = rng.random_range(from..=other.len());
                let at = rng.random_range(0..=len);
                out.splice(at..at, other[from..to].iter().copied());
            }
            _ => {
                let at = rng.random_range(0..=len);
                let any: u8 = rng.random();
                out.insert(at, any);
            }
        }
    }
    out
}
