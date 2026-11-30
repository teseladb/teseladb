//! BLAKE2b-512 and BLAKE2s-256 (RFC 7693, unkeyed) and BLAKE3 (its specification, unkeyed hashing with a 32-byte
//! output): the digests the SQL function `digest()` names besides MD5 and SHA-2.

/// The `BLAKE2b` digest of 64 bytes of `data`.
#[must_use]
#[expect(
    clippy::many_single_char_names,
    reason = "the names of the state, the message and the hash in RFC 7693"
)]
#[expect(
    clippy::cast_possible_truncation,
    reason = "the counter of 128 bits is taken apart into its two words"
)]
pub fn blake2b512(data: &[u8]) -> [u8; 64] {
    const IV: [u64; 8] = [
        0x6a09_e667_f3bc_c908,
        0xbb67_ae85_84ca_a73b,
        0x3c6e_f372_fe94_f82b,
        0xa54f_f53a_5f1d_36f1,
        0x510e_527f_ade6_82d1,
        0x9b05_688c_2b3e_6c1f,
        0x1f83_d9ab_fb41_bd6b,
        0x5be0_cd19_137e_2179,
    ];
    let mut h = IV;
    h[0] ^= 0x0101_0000 ^ 64;
    let blocks = data.len().div_ceil(128).max(1);
    for index in 0..blocks {
        let start = index * 128;
        let end = (start + 128).min(data.len());
        let mut block = [0u8; 128];
        block[..end - start].copy_from_slice(&data[start..end]);
        let mut m = [0u64; 16];
        for (word, bytes) in m.iter_mut().zip(block.as_chunks::<8>().0) {
            *word = u64::from_le_bytes(*bytes);
        }
        let last = index + 1 == blocks;
        let counter = end as u128;
        let mut v = [0u64; 16];
        v[..8].copy_from_slice(&h);
        v[8..].copy_from_slice(&IV);
        v[12] ^= counter as u64;
        v[13] ^= (counter >> 64) as u64;
        if last {
            v[14] = !v[14];
        }
        for round in 0..12 {
            let s = &SIGMA[round % 10];
            let mut g = |a: usize, b: usize, c: usize, d: usize, x: u64, y: u64| {
                v[a] = v[a].wrapping_add(v[b]).wrapping_add(x);
                v[d] = (v[d] ^ v[a]).rotate_right(32);
                v[c] = v[c].wrapping_add(v[d]);
                v[b] = (v[b] ^ v[c]).rotate_right(24);
                v[a] = v[a].wrapping_add(v[b]).wrapping_add(y);
                v[d] = (v[d] ^ v[a]).rotate_right(16);
                v[c] = v[c].wrapping_add(v[d]);
                v[b] = (v[b] ^ v[c]).rotate_right(63);
            };
            g(0, 4, 8, 12, m[s[0]], m[s[1]]);
            g(1, 5, 9, 13, m[s[2]], m[s[3]]);
            g(2, 6, 10, 14, m[s[4]], m[s[5]]);
            g(3, 7, 11, 15, m[s[6]], m[s[7]]);
            g(0, 5, 10, 15, m[s[8]], m[s[9]]);
            g(1, 6, 11, 12, m[s[10]], m[s[11]]);
            g(2, 7, 8, 13, m[s[12]], m[s[13]]);
            g(3, 4, 9, 14, m[s[14]], m[s[15]]);
        }
        for i in 0..8 {
            h[i] ^= v[i] ^ v[i + 8];
        }
    }
    let mut out = [0u8; 64];
    for (bytes, word) in out.as_chunks_mut::<8>().0.iter_mut().zip(h) {
        bytes.copy_from_slice(&word.to_le_bytes());
    }
    out
}

/// The `BLAKE2s` digest of 32 bytes of `data`.
#[must_use]
#[expect(
    clippy::cast_possible_truncation,
    reason = "the counter of 64 bits is taken apart into its two words"
)]
pub fn blake2s256(data: &[u8]) -> [u8; 32] {
    const IV: [u32; 8] = [
        0x6a09_e667,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];
    let mut h = IV;
    h[0] ^= 0x0101_0000 ^ 32;
    let blocks = data.len().div_ceil(64).max(1);
    for index in 0..blocks {
        let start = index * 64;
        let end = (start + 64).min(data.len());
        let mut block = [0u8; 64];
        block[..end - start].copy_from_slice(&data[start..end]);
        let mut m = [0u32; 16];
        for (word, bytes) in m.iter_mut().zip(block.as_chunks::<4>().0) {
            *word = u32::from_le_bytes(*bytes);
        }
        let last = index + 1 == blocks;
        let counter = end as u64;
        let mut v = [0u32; 16];
        v[..8].copy_from_slice(&h);
        v[8..].copy_from_slice(&IV);
        v[12] ^= counter as u32;
        v[13] ^= (counter >> 32) as u32;
        if last {
            v[14] = !v[14];
        }
        for s in &SIGMA {
            let mut g = |a: usize, b: usize, c: usize, d: usize, x: u32, y: u32| {
                v[a] = v[a].wrapping_add(v[b]).wrapping_add(x);
                v[d] = (v[d] ^ v[a]).rotate_right(16);
                v[c] = v[c].wrapping_add(v[d]);
                v[b] = (v[b] ^ v[c]).rotate_right(12);
                v[a] = v[a].wrapping_add(v[b]).wrapping_add(y);
                v[d] = (v[d] ^ v[a]).rotate_right(8);
                v[c] = v[c].wrapping_add(v[d]);
                v[b] = (v[b] ^ v[c]).rotate_right(7);
            };
            g(0, 4, 8, 12, m[s[0]], m[s[1]]);
            g(1, 5, 9, 13, m[s[2]], m[s[3]]);
            g(2, 6, 10, 14, m[s[4]], m[s[5]]);
            g(3, 7, 11, 15, m[s[6]], m[s[7]]);
            g(0, 5, 10, 15, m[s[8]], m[s[9]]);
            g(1, 6, 11, 12, m[s[10]], m[s[11]]);
            g(2, 7, 8, 13, m[s[12]], m[s[13]]);
            g(3, 4, 9, 14, m[s[14]], m[s[15]]);
        }
        for i in 0..8 {
            h[i] ^= v[i] ^ v[i + 8];
        }
    }
    let mut out = [0u8; 32];
    for (bytes, word) in out.as_chunks_mut::<4>().0.iter_mut().zip(h) {
        bytes.copy_from_slice(&word.to_le_bytes());
    }
    out
}

/// The order the message words enter each round of BLAKE2.
const SIGMA: [[usize; 16]; 10] = [
    [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
    [14, 10, 4, 8, 9, 15, 13, 6, 1, 12, 0, 2, 11, 7, 5, 3],
    [11, 8, 12, 0, 5, 2, 15, 13, 10, 14, 3, 6, 7, 1, 9, 4],
    [7, 9, 3, 1, 13, 12, 11, 14, 2, 6, 5, 10, 4, 0, 15, 8],
    [9, 0, 5, 7, 2, 4, 10, 15, 14, 1, 11, 12, 6, 8, 3, 13],
    [2, 12, 6, 10, 0, 11, 8, 3, 4, 13, 7, 5, 15, 14, 1, 9],
    [12, 5, 1, 15, 14, 13, 4, 10, 0, 7, 6, 3, 9, 2, 8, 11],
    [13, 11, 7, 14, 12, 1, 3, 9, 5, 0, 15, 4, 8, 6, 2, 10],
    [6, 15, 14, 9, 11, 3, 0, 8, 12, 2, 13, 7, 1, 4, 10, 5],
    [10, 2, 8, 4, 7, 6, 1, 5, 15, 11, 9, 14, 3, 12, 13, 0],
];

const B3_IV: [u32; 8] = [
    0x6A09_E667,
    0xBB67_AE85,
    0x3C6E_F372,
    0xA54F_F53A,
    0x510E_527F,
    0x9B05_688C,
    0x1F83_D9AB,
    0x5BE0_CD19,
];
const CHUNK_START: u32 = 1;
const CHUNK_END: u32 = 2;
const PARENT: u32 = 4;
const ROOT: u32 = 8;
const CHUNK_LEN: usize = 1024;
const BLOCK_LEN: usize = 64;
const PERMUTATION: [usize; 16] = [2, 6, 3, 10, 7, 0, 4, 13, 1, 11, 12, 5, 9, 14, 15, 8];

/// The BLAKE3 compression function: the 16 words of its state after the seven rounds.
#[expect(
    clippy::cast_possible_truncation,
    reason = "the counter of 64 bits is taken apart into its two words"
)]
fn b3_compress(cv: &[u32; 8], block: &[u32; 16], counter: u64, len: u32, flags: u32) -> [u32; 16] {
    let mut v = [
        cv[0],
        cv[1],
        cv[2],
        cv[3],
        cv[4],
        cv[5],
        cv[6],
        cv[7],
        B3_IV[0],
        B3_IV[1],
        B3_IV[2],
        B3_IV[3],
        counter as u32,
        (counter >> 32) as u32,
        len,
        flags,
    ];
    let mut m = *block;
    for round in 0..7 {
        let mut g = |a: usize, b: usize, c: usize, d: usize, x: u32, y: u32| {
            v[a] = v[a].wrapping_add(v[b]).wrapping_add(x);
            v[d] = (v[d] ^ v[a]).rotate_right(16);
            v[c] = v[c].wrapping_add(v[d]);
            v[b] = (v[b] ^ v[c]).rotate_right(12);
            v[a] = v[a].wrapping_add(v[b]).wrapping_add(y);
            v[d] = (v[d] ^ v[a]).rotate_right(8);
            v[c] = v[c].wrapping_add(v[d]);
            v[b] = (v[b] ^ v[c]).rotate_right(7);
        };
        g(0, 4, 8, 12, m[0], m[1]);
        g(1, 5, 9, 13, m[2], m[3]);
        g(2, 6, 10, 14, m[4], m[5]);
        g(3, 7, 11, 15, m[6], m[7]);
        g(0, 5, 10, 15, m[8], m[9]);
        g(1, 6, 11, 12, m[10], m[11]);
        g(2, 7, 8, 13, m[12], m[13]);
        g(3, 4, 9, 14, m[14], m[15]);
        if round < 6 {
            m = std::array::from_fn(|i| m[PERMUTATION[i]]);
        }
    }
    for i in 0..8 {
        v[i] ^= v[i + 8];
        v[i + 8] ^= cv[i];
    }
    v
}

/// The 16 little-endian words of a block of at most 64 bytes, padded with zeros.
fn b3_words(bytes: &[u8]) -> [u32; 16] {
    let mut block = [0u8; BLOCK_LEN];
    block[..bytes.len()].copy_from_slice(bytes);
    std::array::from_fn(|i| {
        u32::from_le_bytes(block[4 * i..4 * i + 4].try_into().expect("four bytes"))
    })
}

/// What the last compression of a node needs: its chaining value, block, length, counter and flags. The root
/// compresses it again with the root flag.
struct B3Output {
    cv: [u32; 8],
    block: [u32; 16],
    counter: u64,
    len: u32,
    flags: u32,
}

impl B3Output {
    fn chaining_value(&self) -> [u32; 8] {
        let words = b3_compress(&self.cv, &self.block, self.counter, self.len, self.flags);
        std::array::from_fn(|i| words[i])
    }
}

/// The output of a chunk of at most 1,024 bytes, with its counter.
#[expect(clippy::cast_possible_truncation, reason = "a block is at most 64 bytes")]
fn b3_chunk(chunk: &[u8], counter: u64) -> B3Output {
    let mut cv = B3_IV;
    let blocks: Vec<&[u8]> =
        if chunk.is_empty() { vec![&[][..]] } else { chunk.chunks(BLOCK_LEN).collect() };
    let last = blocks.len() - 1;
    for (index, block) in blocks.iter().enumerate() {
        let mut flags = 0;
        if index == 0 {
            flags |= CHUNK_START;
        }
        if index == last {
            return B3Output {
                cv,
                block: b3_words(block),
                counter,
                len: block.len() as u32,
                flags: flags | CHUNK_END,
            };
        }
        let words = b3_compress(&cv, &b3_words(block), counter, BLOCK_LEN as u32, flags);
        cv = std::array::from_fn(|i| words[i]);
    }
    unreachable!("a chunk has a last block")
}

/// The output of a parent node from the chaining values of its two children.
#[expect(clippy::cast_possible_truncation, reason = "a block is 64 bytes")]
fn b3_parent(left: [u32; 8], right: [u32; 8]) -> B3Output {
    let mut block = [0u32; 16];
    block[..8].copy_from_slice(&left);
    block[8..].copy_from_slice(&right);
    B3Output { cv: B3_IV, block, counter: 0, len: BLOCK_LEN as u32, flags: PARENT }
}

/// The output of the subtree over `data`, whose first chunk has the counter `first`: the left subtree has the
/// greatest power of two of chunks that leaves at least one chunk for the right.
fn b3_subtree(data: &[u8], first: u64) -> B3Output {
    if data.len() <= CHUNK_LEN {
        return b3_chunk(data, first);
    }
    let chunks = data.len().div_ceil(CHUNK_LEN);
    let left_chunks = 1usize << (usize::BITS - 1 - (chunks - 1).leading_zeros());
    let split = left_chunks * CHUNK_LEN;
    let left = b3_subtree(&data[..split], first).chaining_value();
    let right = b3_subtree(&data[split..], first + left_chunks as u64).chaining_value();
    b3_parent(left, right)
}

/// The BLAKE3 digest of 32 bytes of `data`.
#[must_use]
pub fn blake3(data: &[u8]) -> [u8; 32] {
    let root = b3_subtree(data, 0);
    let words = b3_compress(&root.cv, &root.block, root.counter, root.len, root.flags | ROOT);
    let mut out = [0u8; 32];
    for (bytes, word) in out.as_chunks_mut::<4>().0.iter_mut().zip(words) {
        bytes.copy_from_slice(&word.to_le_bytes());
    }
    out
}
