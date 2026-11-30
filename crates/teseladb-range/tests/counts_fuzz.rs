//! The local key of a range's counts (007 FR-039, 025 FR-056, `doc_count::Counts`) in its three layouts — the
//! documents alone (the earliest binaries), the documents and their bytes (0.2.2, and the newer state without
//! intents, marked in the high bit), and the documents, the bytes and the intents — against random counts and
//! damaged bytes (025 FR-092). Each layout reads back as the contract says: whole with the intents, with the
//! intents as none under the mark, and estimated without either; any bytes give counts or nothing, never a
//! panic; and counts read from any bytes are written and read back the same.
//!
//! By default a fixed number of inputs from fixed seeds; `TESELADB_FUZZ_SECS=<n>` runs `n` seconds with seeds that
//! change every batch (`scripts/fuzz-sql-24h.sh`), and `TESELADB_FUZZ_SEED` replays one seed.

use std::collections::BTreeMap;
use std::time::Instant;

use teseladb_range::doc_count::{Coll, Counts, NO_INTENTS};
use teseladb_sqltest::fuzz::{self, Budget};
use teseladb_sqltest::rand::StdRng;

const CASES: u64 = if cfg!(miri) { 200 } else { 100_000 };

fn budget() -> Budget {
    Budget::parse(
        std::env::var("TESELADB_FUZZ_SECS").ok().as_deref(),
        std::env::var("TESELADB_FUZZ_SEED").ok().as_deref(),
    )
}

fn coll(rng: &mut StdRng) -> Coll {
    if rng.random_bool(0.8) {
        (rng.random_range(0..3u32), rng.random_range(0..16u32))
    } else {
        (rng.random(), rng.random())
    }
}

fn number(rng: &mut StdRng) -> u64 {
    match rng.random_range(0..4u8) {
        0 => 0,
        1 => rng.random_range(1..1_000u64),
        2 => *fuzz::pick(rng, &[1, u64::from(u32::MAX), u64::MAX]),
        _ => rng.random(),
    }
}

/// Counts as a range keeps them: an entry index never reaches the high bit the newer layout marks.
fn counts(rng: &mut StdRng) -> Counts {
    let mut docs = BTreeMap::new();
    for _ in 0..rng.random_range(0..6u8) {
        docs.insert(coll(rng), number(rng));
    }
    let mut sizes = BTreeMap::new();
    for _ in 0..rng.random_range(0..6u8) {
        sizes.insert(coll(rng), (number(rng), number(rng)));
    }
    let index = |rng: &mut StdRng| match rng.random_range(0..3u8) {
        0 => 0,
        1 => rng.random_range(1..10_000u64),
        _ => rng.random_range(0..NO_INTENTS),
    };
    Counts { docs, dirty_at: index(rng), sizes, unsized_at: index(rng), intents: number(rng) }
}

/// The bytes of each layout of `c`.
fn layouts(c: &Counts) -> Vec<Vec<u8>> {
    let sized = c.encode_with(None);
    let docs_only = sized[..16 + 16 * c.docs.len()].to_vec();
    vec![
        c.encode(),
        sized,
        docs_only,
        c.encode_counted(true, 0),
        c.encode_counted(true, c.intents.max(1)),
        c.encode_counted(false, c.intents),
    ]
}

#[test]
fn each_layout_reads_back_as_the_contract_says() {
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x434f_554e,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let c = counts(rng);
            // The documents, the bytes and the intents: whole.
            assert_eq!(Counts::decode(&c.encode()), Some(c.clone()));
            let n = c.intents.max(1);
            let with = Counts { intents: n, ..c.clone() };
            assert_eq!(Counts::decode(&c.encode_counted(true, n)), Some(with));
            // The newer state without intents unresolved: whole, with none.
            let none = Counts { intents: 0, ..c.clone() };
            assert_eq!(Counts::decode(&c.encode_counted(true, 0)), Some(none));
            // The layout of 0.2.2: estimated from the first entry at least, without intents.
            let dirty_at = c.dirty_at.max(1);
            let old = Counts {
                dirty_at,
                unsized_at: c.unsized_at.max(dirty_at),
                intents: 0,
                ..c.clone()
            };
            assert_eq!(c.encode_counted(false, c.intents), c.encode_with(None));
            assert_eq!(Counts::decode(&c.encode_with(None)), Some(old));
            // The documents alone: their bytes not known.
            let docs_only = &c.encode_with(None)[..16 + 16 * c.docs.len()];
            let earliest = Counts {
                docs: c.docs.clone(),
                dirty_at,
                sizes: BTreeMap::new(),
                unsized_at: 1,
                intents: 0,
            };
            assert_eq!(Counts::decode(docs_only), Some(earliest));
        },
    );
}

#[test]
fn damaged_counts_read_as_counts_that_write_and_read_back_the_same_or_as_nothing() {
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x434f_554f,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let mine = layouts(&counts(rng));
            let others = layouts(&counts(rng));
            let bytes = fuzz::pick(rng, &mine);
            let other = fuzz::pick(rng, &others);
            let damaged = if rng.random_bool(0.1) {
                fuzz::random_bytes(rng, 128)
            } else {
                fuzz::damage(rng, bytes, 4, other)
            };
            if let Some(read) = Counts::decode(&damaged) {
                assert_eq!(Counts::decode(&read.encode()), Some(read.clone()), "{damaged:?}");
            }
        },
    );
}
