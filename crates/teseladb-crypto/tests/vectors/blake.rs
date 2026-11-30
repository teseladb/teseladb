//! BLAKE2b-512 and BLAKE2s-256 (RFC 7693, appendices A and B, and the empty input) and BLAKE3 with its 32-byte
//! output (the vectors of its specification: the empty input, one byte and "abc"), and the tree of BLAKE3 over
//! inputs of several chunks of 1,024 bytes.

use teseladb_crypto::blake::{blake2b512, blake2s256, blake3};

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    })
}

#[test]
fn blake2b_gives_the_digests_of_rfc_7693() {
    assert_eq!(
        hex(&blake2b512(b"abc")),
        "ba80a53f981c4d0d6a2797b69f12f6e94c212f14685ac4b74b12bb6fdbffa2d17d87c5392aab792dc252d5de4533cc9518d38aa8dbf1925ab92386edd4009923"
    );
    assert_eq!(
        hex(&blake2b512(b"")),
        "786a02f742015903c6c6fd852552d272912f4740e15847618a86e217f71f5419d25e1031afee585313896444934eb04b903a685b1448b755d56f701afe9be2ce"
    );
}

#[test]
fn blake2s_gives_the_digests_of_rfc_7693() {
    assert_eq!(
        hex(&blake2s256(b"abc")),
        "508c5e8c327c14e2e1a72ba34eeb452f37458b209ed63a294d999b4c86675982"
    );
    assert_eq!(
        hex(&blake2s256(b"")),
        "69217a3079908094e11121d042354a7c1f55b6482ca1a51e1b250dfd1ed0eef9"
    );
}

#[test]
fn blake3_gives_the_digests_of_its_specification() {
    assert_eq!(
        hex(&blake3(b"")),
        "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262"
    );
    assert_eq!(
        hex(&blake3(&[0])),
        "2d3adedff11b61f14c886e35afa036736dcd87a74d27b5c1510225d0f592e213"
    );
    assert_eq!(
        hex(&blake3(b"abc")),
        "6437b3ac38465133ffb63b75273a8db548c558465d79db03fd359c6cd5bd9d85"
    );
}

#[test]
fn a_block_boundary_and_a_chunk_boundary_change_the_digests() {
    let input: Vec<u8> = (0..5_000_u32).map(|i| u8::try_from(i % 251).expect("a byte")).collect();
    // Every length around the boundaries of a block (64 and 128 bytes) and of a chunk of BLAKE3 (1,024 bytes) gives
    // a digest of its own.
    let lengths =
        [63, 64, 65, 127, 128, 129, 1_023, 1_024, 1_025, 2_048, 2_049, 3_072, 4_096, 5_000];
    let mut seen = std::collections::HashSet::new();
    for length in lengths {
        assert!(seen.insert(blake3(&input[..length])), "blake3 of {length} bytes repeats");
        assert!(
            seen.insert(blake2b512(&input[..length])[..32].try_into().expect("32 bytes")),
            "blake2b of {length}"
        );
        assert!(seen.insert(blake2s256(&input[..length])), "blake2s of {length} bytes repeats");
    }
}
