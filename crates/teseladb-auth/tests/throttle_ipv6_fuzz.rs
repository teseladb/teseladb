//! The `/64` an IPv6 address counts for in the table of failed attempts (025 FR-071, FR-076, FR-092, security review
//! R54), against every way an address is written: in full or with leading zeros dropped, in either case, with the
//! longest run of zeros or any other run shortened to `::`, with a zone, and an IPv4 address written as IPv6. Every
//! spelling of an address of one `/64` counts with the others of that block and never with another block's; text of
//! any characters near an address never panics, counts as itself or as its block, and the table holds at most a
//! bound proportional to the text while it reads it.
//!
//! By default a fixed number of inputs from fixed seeds; `TESELADB_FUZZ_SECS=<n>` runs `n` seconds with seeds that
//! change every batch (`scripts/fuzz-sql-24h.sh`), and `TESELADB_FUZZ_SEED` replays one seed.

use std::time::Instant;

use teseladb_auth::throttle::{FailedLogins, MAX_FAILURES_PER_ADDRESS};
use teseladb_sqltest::fuzz::{self, Budget, assert_bounded};
use teseladb_sqltest::rand::StdRng;

teseladb_sqltest::peak_allocator!();

const CASES: u64 = if cfg!(miri) { 20 } else { 5_000 };

fn budget() -> Budget {
    Budget::parse(
        std::env::var("TESELADB_FUZZ_SECS").ok().as_deref(),
        std::env::var("TESELADB_FUZZ_SEED").ok().as_deref(),
    )
}

/// A group: zero often, so that runs of zeros come.
fn group(rng: &mut StdRng) -> u16 {
    if rng.random_bool(0.4) { 0 } else { rng.random() }
}

/// `groups` written one of the ways an address is written.
fn spelled(rng: &mut StdRng, groups: &[u16; 8]) -> String {
    let upper = rng.random_bool(0.3);
    let full = rng.random_bool(0.3);
    let one = |g: u16| {
        let text = if full { format!("{g:04x}") } else { format!("{g:x}") };
        if upper { text.to_uppercase() } else { text }
    };
    // The runs of zeros, one of which may be shortened.
    let mut runs = Vec::new();
    let mut at = 0;
    while at < 8 {
        if groups[at] == 0 {
            let start = at;
            while at < 8 && groups[at] == 0 {
                at += 1;
            }
            runs.push(start..at);
        } else {
            at += 1;
        }
    }
    let text = match runs.is_empty() || rng.random_bool(0.2) {
        true => groups.iter().map(|&g| one(g)).collect::<Vec<_>>().join(":"),
        false => {
            let run = fuzz::pick(rng, &runs).clone();
            // Any part of the run, one group at least.
            let start = rng.random_range(run.start..run.end);
            let end = rng.random_range(start + 1..=run.end);
            let head: Vec<String> = groups[..start].iter().map(|&g| one(g)).collect();
            let tail: Vec<String> = groups[end..].iter().map(|&g| one(g)).collect();
            format!("{}::{}", head.join(":"), tail.join(":"))
        }
    };
    if rng.random_bool(0.2) { format!("{text}%eth{}", rng.random_range(0..3u8)) } else { text }
}

fn fail(table: &mut FailedLogins, address: &str) {
    let ((), peak) = peak_bytes(|| table.failed(Some(address), None, 0));
    assert_bounded(peak, address.len(), 16, 1024, "a failure from an address");
}

#[test]
fn every_spelling_of_an_address_counts_for_its_block_and_no_other() {
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x3634_3031,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let mut groups = [0u16; 8];
            for g in &mut groups {
                *g = group(rng);
            }
            let mut table = FailedLogins::new();
            for _ in 0..MAX_FAILURES_PER_ADDRESS {
                // Another address of the same block, spelled any way.
                let mut other = groups;
                for g in &mut other[4..] {
                    *g = group(rng);
                }
                fail(&mut table, &spelled(rng, &other));
            }
            let mut same = groups;
            same[7] = same[7].wrapping_add(1);
            let asked = spelled(rng, &same);
            assert!(table.refuses(Some(&asked), None, 1), "{asked} is of the block of {groups:x?}");
            let mut next = groups;
            let which = rng.random_range(0..4usize);
            next[which] = next[which].wrapping_add(1);
            let asked = spelled(rng, &next);
            assert!(
                !table.refuses(Some(&asked), None, 1),
                "{asked} is not of the block of {groups:x?}"
            );
        },
    );
}

#[test]
fn an_ipv4_address_written_as_ipv6_counts_as_itself() {
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x3634_3032,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let v4 =
                format!("10.{}.{}.{}", rng.random::<u8>(), rng.random::<u8>(), rng.random::<u8>());
            let prefix = *fuzz::pick(rng, &["::ffff:", "::FFFF:"]);
            let mut table = FailedLogins::new();
            for _ in 0..MAX_FAILURES_PER_ADDRESS {
                fail(&mut table, &format!("{prefix}{v4}"));
            }
            assert!(table.refuses(Some(&v4), None, 1), "{v4}");
            assert!(!table.refuses(Some("::1"), None, 1));
        },
    );
}

#[test]
fn text_of_any_characters_near_an_address_counts_as_itself_or_its_block() {
    const PIECES: [&str; 14] =
        ["1", "ff", "FFFF", "12345", ":", "::", ":::", "%", "eth0", ".", "10.0.0.1", "+", "g", "ñ"];
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x3634_3033,
        CASES * 4,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let text: String =
                (0..rng.random_range(0..12u8)).map(|_| *fuzz::pick(rng, &PIECES)).collect();
            let mut table = FailedLogins::new();
            for _ in 0..MAX_FAILURES_PER_ADDRESS {
                fail(&mut table, &text);
            }
            assert!(table.refuses(Some(&text), None, 1), "{text:?} counts for its own key");
            assert_eq!(table.followed(), 1, "{text:?} is one key");
        },
    );
}
