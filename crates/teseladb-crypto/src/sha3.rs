//! SHA-3 (FIPS 202): the fixed-length digests over Keccak-f[1600].

const ROUNDS: [u64; 24] = [
    0x0000_0000_0000_0001,
    0x0000_0000_0000_8082,
    0x8000_0000_0000_808a,
    0x8000_0000_8000_8000,
    0x0000_0000_0000_808b,
    0x0000_0000_8000_0001,
    0x8000_0000_8000_8081,
    0x8000_0000_0000_8009,
    0x0000_0000_0000_008a,
    0x0000_0000_0000_0088,
    0x0000_0000_8000_8009,
    0x0000_0000_8000_000a,
    0x0000_0000_8000_808b,
    0x8000_0000_0000_008b,
    0x8000_0000_0000_8089,
    0x8000_0000_0000_8003,
    0x8000_0000_0000_8002,
    0x8000_0000_0000_0080,
    0x0000_0000_0000_800a,
    0x8000_0000_8000_000a,
    0x8000_0000_8000_8081,
    0x8000_0000_0000_8080,
    0x0000_0000_8000_0001,
    0x8000_0000_8000_8008,
];

/// The bytes of the state.
const STATE: usize = 200;

fn permute(a: &mut [u64; 25]) {
    for round in ROUNDS {
        let parity: [u64; 5] =
            std::array::from_fn(|x| a[x] ^ a[x + 5] ^ a[x + 10] ^ a[x + 15] ^ a[x + 20]);
        for (i, lane) in a.iter_mut().enumerate() {
            *lane ^= parity[(i + 4) % 5] ^ parity[(i + 1) % 5].rotate_left(1);
        }
        // Rho and pi: each lane goes to the place of the next one, turned by a triangular number.
        let (mut x, mut y, mut moved) = (1, 0, a[1]);
        for t in 0..24u32 {
            (x, y) = (y, (2 * x + 3 * y) % 5);
            let turned = moved.rotate_left((t + 1) * (t + 2) / 2 % 64);
            moved = std::mem::replace(&mut a[x + 5 * y], turned);
        }
        for row in a.as_chunks_mut::<5>().0 {
            let old = *row;
            for (x, lane) in row.iter_mut().enumerate() {
                *lane = old[x] ^ (!old[(x + 1) % 5] & old[(x + 2) % 5]);
            }
        }
        a[0] ^= round;
    }
}

fn absorb(state: &mut [u64; 25], block: &[u8]) {
    for (lane, bytes) in state.iter_mut().zip(block.as_chunks::<8>().0) {
        *lane ^= u64::from_le_bytes(*bytes);
    }
    permute(state);
}

/// The SHA-3 digest of `N` bytes of `data`: 28, 32, 48 or 64.
#[must_use]
pub fn sha3<const N: usize>(data: &[u8]) -> [u8; N] {
    let rate = STATE - 2 * N;
    let mut state = [0u64; 25];
    let blocks = data.chunks_exact(rate);
    let rest = blocks.remainder();
    blocks.for_each(|block| absorb(&mut state, block));
    let mut last = [0u8; STATE];
    last[..rest.len()].copy_from_slice(rest);
    last[rest.len()] = 0x06;
    last[rate - 1] |= 0x80;
    absorb(&mut state, &last[..rate]);
    let mut out = [0u8; N];
    for (o, lane) in out.chunks_mut(8).zip(state) {
        o.copy_from_slice(&lane.to_le_bytes()[..o.len()]);
    }
    out
}
