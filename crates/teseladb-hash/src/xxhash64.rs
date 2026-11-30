//! XXH64, written from the published xxHash specification (`doc/xxhash_spec.md` of the xxHash
//! project): the content checksum of a Zstandard frame keeps its low 32 bits, and the Bloom filters
//! of Parquet hash their values with it (seed 0).

const P1: u64 = 0x9E37_79B1_85EB_CA87;
const P2: u64 = 0xC2B2_AE3D_27D4_EB4F;
const P3: u64 = 0x1656_67B1_9E37_79F9;
const P4: u64 = 0x85EB_CA77_C2B2_AE63;
const P5: u64 = 0x27D4_EB2F_1656_67C5;
/// Bytes of a stripe: four lanes of eight.
const STRIPE: usize = 32;

fn round(acc: u64, lane: u64) -> u64 {
    acc.wrapping_add(lane.wrapping_mul(P2)).rotate_left(31).wrapping_mul(P1)
}

fn merge(acc: u64, v: u64) -> u64 {
    (acc ^ round(0, v)).wrapping_mul(P1).wrapping_add(P4)
}

fn u64_at(b: &[u8]) -> u64 {
    u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
}

fn lanes(seed: u64) -> [u64; 4] {
    [seed.wrapping_add(P1).wrapping_add(P2), seed.wrapping_add(P2), seed, seed.wrapping_sub(P1)]
}

fn stripe(v: &mut [u64; 4], s: &[u8]) {
    for (k, acc) in v.iter_mut().enumerate() {
        *acc = round(*acc, u64_at(&s[8 * k..]));
    }
}

fn converge(v: &[u64; 4]) -> u64 {
    let mut h = v[0]
        .rotate_left(1)
        .wrapping_add(v[1].rotate_left(7))
        .wrapping_add(v[2].rotate_left(12))
        .wrapping_add(v[3].rotate_left(18));
    for acc in v {
        h = merge(h, *acc);
    }
    h
}

/// The end of the hash: the bytes left after the stripes, then the avalanche.
fn tail(mut h: u64, mut rest: &[u8]) -> u64 {
    while rest.len() >= 8 {
        h = (h ^ round(0, u64_at(rest))).rotate_left(27).wrapping_mul(P1).wrapping_add(P4);
        rest = &rest[8..];
    }
    if rest.len() >= 4 {
        let w = u64::from(u32::from_le_bytes([rest[0], rest[1], rest[2], rest[3]]));
        h = (h ^ w.wrapping_mul(P1)).rotate_left(23).wrapping_mul(P2).wrapping_add(P3);
        rest = &rest[4..];
    }
    for &b in rest {
        h = (h ^ u64::from(b).wrapping_mul(P5)).rotate_left(11).wrapping_mul(P1);
    }
    h ^= h >> 33;
    h = h.wrapping_mul(P2);
    h ^= h >> 29;
    h = h.wrapping_mul(P3);
    h ^ (h >> 32)
}

/// XXH64 of `data` with seed 0.
#[must_use]
pub fn xxh64(data: &[u8]) -> u64 {
    xxh64_with_seed(data, 0)
}

/// XXH64 of `data` with seed `seed`.
#[must_use]
pub fn xxh64_with_seed(data: &[u8], seed: u64) -> u64 {
    let mut rest = data;
    let h = if data.len() >= STRIPE {
        let mut v = lanes(seed);
        while rest.len() >= STRIPE {
            stripe(&mut v, rest);
            rest = &rest[STRIPE..];
        }
        converge(&v)
    } else {
        seed.wrapping_add(P5)
    };
    tail(h.wrapping_add(data.len() as u64), rest)
}

/// XXH64 over data given in pieces: the same value as [`xxh64_with_seed`] of their
/// concatenation.
#[derive(Clone, Debug)]
pub struct Xxh64 {
    seed: u64,
    v: [u64; 4],
    /// Bytes of a stripe not complete yet.
    buf: [u8; STRIPE],
    held: usize,
    total: u64,
}

impl Xxh64 {
    /// A hash with seed `seed` over no data yet.
    #[must_use]
    pub fn new(seed: u64) -> Xxh64 {
        Xxh64 { seed, v: lanes(seed), buf: [0; STRIPE], held: 0, total: 0 }
    }

    /// Adds `data`.
    pub fn update(&mut self, mut data: &[u8]) {
        self.total += data.len() as u64;
        if self.held > 0 {
            let take = (STRIPE - self.held).min(data.len());
            self.buf[self.held..self.held + take].copy_from_slice(&data[..take]);
            self.held += take;
            data = &data[take..];
            if self.held < STRIPE {
                return;
            }
            let full = self.buf;
            stripe(&mut self.v, &full);
            self.held = 0;
        }
        while data.len() >= STRIPE {
            stripe(&mut self.v, data);
            data = &data[STRIPE..];
        }
        self.buf[..data.len()].copy_from_slice(data);
        self.held = data.len();
    }

    /// The hash of everything added.
    #[must_use]
    pub fn finish(&self) -> u64 {
        let h = if self.total >= STRIPE as u64 {
            converge(&self.v)
        } else {
            self.seed.wrapping_add(P5)
        };
        tail(h.wrapping_add(self.total), &self.buf[..self.held])
    }
}
