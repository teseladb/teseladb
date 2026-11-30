//! XXH64 against the reference values of the xxHash project's sanity check (`xxhsum`'s
//! `BMK_sanityCheck`: a buffer of bytes generated from its primes, hashed with seed 0 and with
//! seed `PRIME32`), and its streaming form against the one-shot one at every split.

use teseladb_hash::{Xxh64, xxh64, xxh64_with_seed};

const PRIME32: u64 = 2_654_435_761;
const PRIME64: u64 = 11_400_714_785_074_694_797;

/// The sanity buffer of the reference: byte `i` is the top byte of a generator that starts at
/// `PRIME32` and is multiplied by `PRIME64` after each byte.
fn sanity_buffer(len: usize) -> Vec<u8> {
    let mut generator = PRIME32;
    (0..len)
        .map(|_| {
            let b = (generator >> 56) as u8;
            generator = generator.wrapping_mul(PRIME64);
            b
        })
        .collect()
}

#[test]
fn the_reference_values_of_the_sanity_check() {
    let buf = sanity_buffer(222);
    let cases: [(usize, u64, u64); 4] = [
        (0, 0, 0xEF46_DB37_51D8_E999),
        (0, PRIME32, 0xAC75_FDA2_929B_17EF),
        (1, 0, 0xE934_A84A_DB05_2768),
        (1, PRIME32, 0x5014_6076_43A9_B4C3),
    ];
    for (len, seed, want) in cases {
        assert_eq!(xxh64_with_seed(&buf[..len], seed), want, "{len} bytes, seed {seed}");
    }
    let longer: [(usize, u64, u64); 4] = [
        (14, 0, 0x8282_DCC4_994E_35C8),
        (14, PRIME32, 0xC3BD_6BF6_3DEB_6DF0),
        (222, 0, 0xB641_AE8C_B691_C174),
        (222, PRIME32, 0x20CB_8AB7_AE10_C14A),
    ];
    for (len, seed, want) in longer {
        assert_eq!(xxh64_with_seed(&buf[..len], seed), want, "{len} bytes, seed {seed}");
    }
}

#[test]
fn short_texts_hash_as_published() {
    assert_eq!(xxh64(b""), 0xEF46_DB37_51D8_E999);
    assert_eq!(xxh64(b"a"), 0xD24E_C4F1_A98C_6E5B);
    assert_eq!(xxh64(b"abc"), 0x44BC_2CF5_AD77_0999);
}

#[test]
fn the_streaming_hash_matches_the_one_shot_at_every_split() {
    let buf = sanity_buffer(300);
    for seed in [0, PRIME32] {
        let whole = xxh64_with_seed(&buf, seed);
        for split in 0..buf.len() {
            let mut h = Xxh64::new(seed);
            h.update(&buf[..split]);
            h.update(&buf[split..]);
            assert_eq!(h.finish(), whole, "split at {split}, seed {seed}");
        }
        // Many small pieces.
        let mut h = Xxh64::new(seed);
        for chunk in buf.chunks(7) {
            h.update(chunk);
        }
        assert_eq!(h.finish(), whole);
    }
}
