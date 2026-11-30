//! The node's reader of archived files against damaged bytes (025 FR-062, FR-066, FR-067, FR-092): a file the
//! node wrote, plain or sealed with the archive's encryption, damaged and read the way the archive reads it, by
//! the ranges each step asks for: the metadata, the columns of each row group and their Bloom filters. Whatever
//! the bytes hold, every step gives a value, asks for ranges or fails, never panics, and never asks again for
//! ranges it was given.
//!
//! By default a fixed number of inputs from fixed seeds; `TESELADB_FUZZ_SECS=<n>` runs `n` seconds with seeds that
//! change every batch (`scripts/fuzz-sql-24h.sh`), and `TESELADB_FUZZ_SEED` replays one seed.

mod support;

use std::ops::Range;
use std::time::Instant;

use teseladb_crypto::at_rest::{CipherMode, KeyRing};
use teseladb_parquet::bytes::Bytes;
use teseladb_parquet::crypt::{Opened, Sealer, edges};
use teseladb_parquet::format::data_type::{ByteArrayType, DoubleType, Int64Type};
use teseladb_parquet::format::errors::Result;
use teseladb_parquet::reader::{Reader, Step};
use teseladb_sqltest::fuzz::{self, Budget};
use teseladb_sqltest::rand::StdRng;

/// Files per test; Miri reads a few.
const CASES: u64 = if cfg!(miri) { 4 } else { 2_000 };
/// The most times one step may ask for ranges: the footer, the metadata and the page index, and some to spare.
const MOST_ASKS: usize = 16;
/// The row groups read of a file whose damaged metadata declares many.
const MOST_GROUPS: usize = 8;
const ID: &[u8] = b"archive/0001";

fn budget() -> Budget {
    Budget::parse(
        std::env::var("TESELADB_FUZZ_SECS").ok().as_deref(),
        std::env::var("TESELADB_FUZZ_SEED").ok().as_deref(),
    )
}

fn fixed_seed(out: &mut [u8]) -> std::io::Result<()> {
    out.fill(0x5a);
    Ok(())
}

fn ring(mode: CipherMode) -> KeyRing {
    KeyRing::new(&[7; 32], mode, fixed_seed, "archive fuzz")
}

/// `data` sealed as the archive seals an object.
fn seal(ring: &KeyRing, data: &[u8]) -> Vec<u8> {
    let mut sealer = Sealer::new(ring, ID).expect("a sealer");
    let mut out = Vec::new();
    for part in data.chunks(4096) {
        out.extend(sealer.push(part).expect("sealed"));
    }
    out.extend(sealer.finish().expect("sealed"));
    out
}

/// Where the reader's ranges come from.
#[expect(clippy::large_enum_variant, reason = "one value per fuzz input, never stored in bulk")]
enum Source<'a> {
    /// A plain file.
    Plain(&'a [u8]),
    /// A sealed object, opened by its header and tail.
    Sealed { opened: Opened, object: &'a [u8] },
}

impl Source<'_> {
    fn len(&self) -> u64 {
        match self {
            Source::Plain(bytes) => bytes.len() as u64,
            Source::Sealed { opened, .. } => opened.plain_len(),
        }
    }

    /// The bytes of `range`, or `None` when the store would fail the read (past the end, or not authentic).
    fn fetch(&self, range: Range<u64>) -> Option<Bytes> {
        if range.start > range.end || range.end > self.len() {
            return None;
        }
        match self {
            Source::Plain(bytes) => {
                Some(Bytes::copy_from_slice(&bytes[range.start as usize..range.end as usize]))
            }
            Source::Sealed { opened, object } => {
                let encrypted = opened.encrypted_range(range.clone());
                let bytes = object.get(encrypted.start as usize..encrypted.end as usize)?;
                opened.read(range, encrypted.start, bytes).ok()
            }
        }
    }
}

/// Runs a step until it gives its value, fetching what it asks for; `None` when it fails or a read fails.
fn step<T>(
    reader: &mut Reader,
    source: &Source<'_>,
    mut ask: impl FnMut(&mut Reader) -> Result<Step<T>>,
) -> Option<T> {
    let mut given: Vec<Range<u64>> = Vec::new();
    for _ in 0..MOST_ASKS {
        match ask(reader) {
            Err(_) => return None,
            Ok(Step::Ready(value)) => return Some(value),
            Ok(Step::Need(ranges)) => {
                assert!(
                    !ranges.is_empty() && ranges.iter().all(|r| !given.contains(r)),
                    "the reader asked for {ranges:?} after it was given {given:?}"
                );
                let data =
                    ranges.iter().map(|r| source.fetch(r.clone())).collect::<Option<Vec<_>>>()?;
                given.extend(ranges.iter().cloned());
                reader.push(ranges, data).ok()?;
            }
        }
    }
    panic!("a step of the reader asked for ranges {MOST_ASKS} times");
}

/// Reads every column of every row group (up to [`MOST_GROUPS`]) and asks each chunk's Bloom filter.
fn read(source: &Source<'_>) {
    let mut reader = Reader::new(source.len());
    let Some(metadata) = step(&mut reader, source, Reader::metadata) else {
        return;
    };
    for group in 0..metadata.num_row_groups().min(MOST_GROUPS) {
        let Some(columns) = step(&mut reader, source, |r| r.columns(group, &[0, 1, 2])) else {
            return;
        };
        let mut keys = Vec::new();
        let mut names = Vec::new();
        let mut scores = Vec::new();
        let mut levels = Vec::new();
        let _ = columns.read::<Int64Type>(0, &mut keys, None);
        let _ = columns.read::<ByteArrayType>(1, &mut names, Some(&mut levels));
        let _ = columns.read::<DoubleType>(2, &mut scores, Some(&mut levels));
        // A column the step did not ask for is refused.
        let _ = columns.read::<Int64Type>(3, &mut keys, None);
        let _ = step(&mut reader, source, |r| r.may_contain(group, 0, &7i64));
        let _ = step(&mut reader, source, |r| r.may_contain(group, 1, &b"name-7"[..]));
        reader.release_chunks();
    }
}

#[test]
fn the_files_undamaged_read_whole() {
    let file = support::test_file().to_vec();
    read(&Source::Plain(&file));
    for mode in [CipherMode::Gcm, CipherMode::Cbc] {
        let ring = ring(mode);
        let object = seal(&ring, &file);
        let (head, tail) = edges(object.len() as u64).expect("edges");
        let opened = Opened::new(
            &ring,
            ID,
            object.len() as u64,
            &object[head.start as usize..head.end as usize],
            &object[tail.start as usize..tail.end as usize],
        )
        .expect("opens");
        assert_eq!(opened.plain_len(), file.len() as u64);
        let source = Source::Sealed { opened, object: &object };
        let mut reader = Reader::new(source.len());
        let metadata = step(&mut reader, &source, Reader::metadata).expect("its metadata");
        assert_eq!(metadata.num_row_groups() as i64, support::GROUPS);
    }
}

#[test]
fn a_damaged_plain_file_is_read_or_refused_by_its_steps() {
    let file = support::test_file().to_vec();
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x7265_6164,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let damaged = if rng.random_bool(0.7) {
                // Near the footer, where the metadata and the page index are.
                let tail = file.len().saturating_sub(rng.random_range(8..2048usize));
                let mut bytes = file[..tail].to_vec();
                bytes.extend(fuzz::damage(rng, &file[tail..], 4, &file[..64]));
                bytes
            } else {
                fuzz::damage(rng, &file, 8, &file[..256])
            };
            read(&Source::Plain(&damaged));
        },
    );
}

#[test]
fn a_damaged_sealed_object_is_refused_or_read_by_its_steps() {
    let file = support::test_file().to_vec();
    let rings = [ring(CipherMode::Gcm), ring(CipherMode::Cbc)];
    let objects: Vec<Vec<u8>> = rings.iter().map(|r| seal(r, &file)).collect();
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x7365_616c,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let which = rng.random_range(0..rings.len());
            let object = fuzz::damage(rng, &objects[which], 3, &objects[1 - which]);
            let Ok((head, tail)) = edges(object.len() as u64) else {
                return;
            };
            let Ok(opened) = Opened::new(
                &rings[which],
                ID,
                object.len() as u64,
                &object[head.start as usize..head.end as usize],
                &object[tail.start as usize..tail.end as usize],
            ) else {
                return;
            };
            read(&Source::Sealed { opened, object: &object });
        },
    );
}
