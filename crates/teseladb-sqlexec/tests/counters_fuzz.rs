//! The counters of a fragment's `SqlEnd` (025 FR-039, FR-067, FR-092, `exchange-frames.md`) against random and
//! damaged bytes: version 2, with the archived files each operator ruled out (`filesPruned`), and version 1 without
//! them. Whatever the bytes, the decoder gives counters or nothing (an older or newer peer), never panics, holds at
//! most a bound proportional to the bytes, and what it gives writes again to bytes that read back the same; counters
//! of version 1 read as those of version 2 with no file ruled out.
//!
//! By default a fixed number of inputs from fixed seeds; `TESELADB_FUZZ_SECS=<n>` runs `n` seconds with seeds that
//! change every batch (`scripts/fuzz-sql-24h.sh`), and `TESELADB_FUZZ_SEED` replays one seed.

use std::time::Instant;

use teseladb_sqlexec::counters::{COUNTERS_VERSION, MOST_OPERATORS, RemoteCounters};
use teseladb_sqlexec::driver::OperatorStats;
use teseladb_sqltest::fuzz::{self, Budget, assert_bounded};
use teseladb_sqltest::rand::StdRng;

teseladb_sqltest::peak_allocator!();

const CASES: u64 = if cfg!(miri) { 200 } else { 50_000 };
/// An operator's counters take 7 bytes at least and some 64 bytes once read.
const PER_BYTE: usize = 16;
const SLACK: usize = 4 << 10;

fn budget() -> Budget {
    Budget::parse(
        std::env::var("TESELADB_FUZZ_SECS").ok().as_deref(),
        std::env::var("TESELADB_FUZZ_SEED").ok().as_deref(),
    )
}

/// A count of any size, small ones more often.
fn count(rng: &mut StdRng) -> u64 {
    match rng.random_range(0..4u8) {
        0 => 0,
        1 => rng.random_range(0..200),
        2 => rng.random::<u64>() >> rng.random_range(0..64u32),
        _ => *fuzz::pick(rng, &[u64::MAX, 1 << 63, (1 << 63) - 1, 127, 128]),
    }
}

fn counters(rng: &mut StdRng) -> RemoteCounters {
    let operators = (0..rng.random_range(0..=MOST_OPERATORS))
        .map(|_| OperatorStats {
            rows: count(rng),
            batches: count(rng),
            steps: count(rng),
            time_micros: count(rng),
            spilled_bytes: count(rng),
            blocks_pruned: count(rng),
            files_pruned: count(rng),
        })
        .collect();
    RemoteCounters { operators, memory_peak: count(rng) }
}

/// Appends `value` as the counters write it.
fn varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push((value as u8) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

/// `counters` as a peer of version 1 writes them: six counts an operator.
fn version_one(counters: &RemoteCounters) -> Vec<u8> {
    let mut out = vec![1];
    varint(&mut out, counters.operators.len() as u64);
    for op in &counters.operators {
        for value in
            [op.rows, op.batches, op.steps, op.time_micros, op.spilled_bytes, op.blocks_pruned]
        {
            varint(&mut out, value);
        }
    }
    varint(&mut out, counters.memory_peak);
    out
}

/// Decodes `bytes` within the bound; what decodes writes again to bytes that read back the same.
fn decode(bytes: &[u8]) -> Option<RemoteCounters> {
    let (decoded, peak) = peak_bytes(|| RemoteCounters::decode(bytes));
    assert_bounded(peak, bytes.len(), PER_BYTE, SLACK, "the counters of an SqlEnd");
    let counters = decoded?;
    assert!(counters.operators.len() <= MOST_OPERATORS);
    let again = counters.encode();
    assert_eq!(again[0], COUNTERS_VERSION);
    assert_eq!(RemoteCounters::decode(&again).as_ref(), Some(&counters));
    Some(counters)
}

#[test]
fn counters_of_both_versions_read_back_as_written() {
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x434e_5431,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let counters = counters(rng);
            assert_eq!(decode(&counters.encode()).as_ref(), Some(&counters));
            let mut older = counters.clone();
            for op in &mut older.operators {
                op.files_pruned = 0;
            }
            assert_eq!(decode(&version_one(&counters)), Some(older));
        },
    );
}

#[test]
fn damaged_and_random_counters_read_or_are_none() {
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x434e_5432,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let bytes = match rng.random_range(0..3u8) {
                0 => fuzz::random_bytes(rng, 128),
                1 => {
                    let (a, b) = (counters(rng), counters(rng));
                    fuzz::damage(rng, &a.encode(), 6, &version_one(&b))
                }
                _ => {
                    // A version byte, then counts of operators past the bound and varints that never end.
                    let mut bytes = vec![*fuzz::pick(rng, &[0, 1, 2, 3, 0xff])];
                    varint(&mut bytes, *fuzz::pick(rng, &[0, 1, 64, 65, u64::MAX]));
                    bytes.extend(std::iter::repeat_n(0x80, rng.random_range(0..12usize)));
                    bytes
                }
            };
            let _ = decode(&bytes);
        },
    );
}
