//! Encrypted archive objects of several 1 MiB chunks (025 FR-066, FR-092): sealed from pieces of any size, opened by
//! their header and tail, and read by ranges that start and end anywhere, across the chunks' edges among them. An
//! object reads back as it was sealed; one damaged (a byte changed in a chunk, two chunks swapped, a chunk dropped, the
//! object cut, the header's chunk size or the tail's length rewritten) is refused, or gives exactly the plain bytes it
//! was sealed with; and a read holds at most a bound proportional to the sealed bytes it was given.
//!
//! By default a fixed number of inputs from fixed seeds; `TESELADB_FUZZ_SECS=<n>` runs `n` seconds with seeds that
//! change every batch (`scripts/fuzz-sql-24h.sh`), and `TESELADB_FUZZ_SEED` replays one seed.

use std::ops::Range;
use std::time::Instant;

use teseladb_crypto::at_rest::{CipherMode, KeyRing};
use teseladb_parquet::crypt::{CHUNK_BYTES, HEADER_LEN, Opened, Sealer, TAIL_LEN, edges, key_id};
use teseladb_sqltest::fuzz::{self, Budget, assert_bounded};
use teseladb_sqltest::rand::StdRng;

teseladb_sqltest::peak_allocator!();

const CASES: u64 = if cfg!(miri) { 2 } else { 400 };
const ID: &[u8] = b"archive/0003";
/// A read holds the sealed bytes' worth of plain bytes and the chunk it opens (its ciphertext and its plain bytes).
const PER_BYTE: usize = 4;
const SLACK: usize = 64 << 10;

fn budget() -> Budget {
    Budget::parse(
        std::env::var("TESELADB_FUZZ_SECS").ok().as_deref(),
        std::env::var("TESELADB_FUZZ_SEED").ok().as_deref(),
    )
}

fn fixed_seed(out: &mut [u8]) -> std::io::Result<()> {
    out.fill(0x6b);
    Ok(())
}

fn ring(mode: CipherMode) -> KeyRing {
    KeyRing::new(&[5; 32], mode, fixed_seed, "sealed chunks fuzz")
}

/// Plain bytes of `len`, each telling its place.
fn plain(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i % 251) as u8 ^ (i >> 20) as u8).collect()
}

/// `data` sealed from pieces of the sizes `rng` draws.
fn seal(rng: &mut StdRng, ring: &KeyRing, data: &[u8]) -> Vec<u8> {
    let mut sealer = Sealer::new(ring, ID).expect("a sealer");
    let mut out = Vec::new();
    let mut rest = data;
    while !rest.is_empty() {
        let size =
            *fuzz::pick(rng, &[1, 4096, CHUNK_BYTES - 1, CHUNK_BYTES, CHUNK_BYTES + 3, usize::MAX]);
        let (piece, after) = rest.split_at(size.min(rest.len()));
        out.extend(sealer.push(piece).expect("sealed"));
        rest = after;
    }
    out.extend(sealer.finish().expect("sealed"));
    out
}

fn open(ring: &KeyRing, object: &[u8]) -> Option<Opened> {
    let (head, tail) = edges(object.len() as u64).ok()?;
    let header = object.get(head.start as usize..head.end as usize)?;
    let _ = key_id(header);
    Opened::new(
        ring,
        ID,
        object.len() as u64,
        header,
        object.get(tail.start as usize..tail.end as usize)?,
    )
    .ok()
}

/// A place near a chunk's edge, or anywhere, up to `len`.
fn place(rng: &mut StdRng, len: u64) -> u64 {
    if len == 0 {
        return 0;
    }
    let chunk = CHUNK_BYTES as u64;
    let edge = chunk * rng.random_range(0..=len / chunk);
    let near = match rng.random_range(0..3u8) {
        0 => edge.saturating_sub(1),
        1 => edge + 1,
        _ => edge,
    };
    if rng.random_bool(0.6) { near.min(len) } else { rng.random_range(0..=len) }
}

/// Reads `range` of `object`; a read that succeeds gives `expected[range]`.
fn read(opened: &Opened, object: &[u8], range: Range<u64>, expected: &[u8]) -> bool {
    let encrypted = opened.encrypted_range(range.clone());
    let Some(bytes) = object.get(encrypted.start as usize..encrypted.end as usize) else {
        return false;
    };
    let (read, peak) = peak_bytes(|| opened.read(range.clone(), encrypted.start, bytes));
    assert_bounded(peak, bytes.len(), PER_BYTE, SLACK, "a range of a sealed object");
    match read {
        Ok(got) => {
            let want = &expected[range.start as usize..range.end as usize];
            assert!(got.as_ref() == want, "{range:?}: other bytes than were sealed");
            true
        }
        Err(_) => false,
    }
}

/// The plain lengths of the objects: none, under one chunk, at and around the edges of one, two and three.
const LENGTHS: [usize; 6] =
    [0, 1, CHUNK_BYTES - 1, CHUNK_BYTES + 1, 2 * CHUNK_BYTES, 2 * CHUNK_BYTES + 17];

#[test]
fn objects_sealed_from_any_pieces_read_back_by_any_range() {
    let rings = [ring(CipherMode::Gcm), ring(CipherMode::Cbc)];
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x5345_4131,
        CASES / 4,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let ring = fuzz::pick(rng, &rings);
            let data = plain(*fuzz::pick(rng, &LENGTHS));
            let object = seal(rng, ring, &data);
            let opened = open(ring, &object).expect("an object as sealed opens");
            assert_eq!(opened.plain_len(), data.len() as u64);
            for _ in 0..4 {
                let (a, b) = (place(rng, data.len() as u64), place(rng, data.len() as u64));
                assert!(read(&opened, &object, a.min(b)..a.max(b), &data), "{a} {b}");
            }
            // A range past the end, or backwards, is refused.
            let len = data.len() as u64;
            assert!(opened.read(len..len + 1, 0, &[]).is_err());
            if len > 0 {
                assert!(opened.read(len..len - 1, 0, &[]).is_err());
            }
        },
    );
}

#[test]
fn a_damaged_object_is_refused_or_gives_the_bytes_it_was_sealed_with() {
    let rings = [ring(CipherMode::Gcm), ring(CipherMode::Cbc)];
    let mut seeds = StdRng::seed_from_u64(0x5345_4132);
    let objects: Vec<(usize, Vec<u8>, Vec<u8>)> = LENGTHS
        .iter()
        .enumerate()
        .map(|(i, &len)| {
            let data = plain(len);
            let object = seal(&mut seeds, &rings[i % 2], &data);
            (i % 2, data, object)
        })
        .collect();
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x5345_4133,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let (which, data, object) = fuzz::pick(rng, &objects);
            let ring = &rings[*which];
            let mut damaged = object.clone();
            let len = damaged.len();
            let chunks = (len - HEADER_LEN - TAIL_LEN).div_ceil(CHUNK_BYTES + 32).max(1);
            match rng.random_range(0..6u8) {
                0 => {
                    let at = rng.random_range(0..len);
                    damaged[at] ^= 1 << rng.random_range(0..8u32);
                }
                1 if chunks >= 2 => {
                    // The first two chunks swapped (each full one a stride of a GCM object; a CBC object's are 16
                    // bytes longer, so there the swap cuts across them, another damage).
                    let stride = damaged.len().min(HEADER_LEN + 2 * (CHUNK_BYTES + 32));
                    if stride == HEADER_LEN + 2 * (CHUNK_BYTES + 32) {
                        let first: Vec<u8> =
                            damaged[HEADER_LEN..HEADER_LEN + CHUNK_BYTES + 32].to_vec();
                        damaged.copy_within(HEADER_LEN + CHUNK_BYTES + 32..stride, HEADER_LEN);
                        damaged[HEADER_LEN + CHUNK_BYTES + 32..stride].copy_from_slice(&first);
                    }
                }
                2 if chunks >= 2 => {
                    // The first chunk dropped.
                    damaged.drain(HEADER_LEN..HEADER_LEN + CHUNK_BYTES + 32);
                }
                3 => damaged.truncate(rng.random_range(0..len)),
                4 => {
                    let size = *fuzz::pick(
                        rng,
                        &[0u32, 1, 16, CHUNK_BYTES as u32 / 2, 16 << 20, u32::MAX],
                    );
                    damaged[8..12].copy_from_slice(&size.to_le_bytes());
                }
                _ => {
                    let plain_len = *fuzz::pick(rng, &[0u64, 1, data.len() as u64 + 1, u64::MAX]);
                    damaged[len - TAIL_LEN..len - 4].copy_from_slice(&plain_len.to_le_bytes());
                }
            }
            let Some(opened) = open(ring, &damaged) else {
                return;
            };
            let plain_len = opened.plain_len().min(data.len() as u64);
            for _ in 0..3 {
                let (a, b) = (place(rng, plain_len), place(rng, plain_len));
                let _ = read(&opened, &damaged, a.min(b)..a.max(b), data);
            }
        },
    );
}
