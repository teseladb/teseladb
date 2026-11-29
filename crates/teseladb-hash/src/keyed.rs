//! A 64-bit hash with a seed, for hash tables and for spreading rows over partitions (D-201).
//!
//! It is not cryptographic. What it gives is speed and a result that depends on a seed its caller keeps: whoever
//! sends the keys does not know the seed, so they cannot choose keys that land together.
//!
//! Each step multiplies two 64-bit words into 128 bits and joins the two halves of the product with XOR. One such
//! step lets the high bits of its input reach few of the low bits of its output, so every input goes through two.

/// The increment of the sequence the keys are derived with: the odd number nearest to 2^64 over the golden ratio.
const GOLDEN: u64 = 0x9e37_79b9_7f4a_7c15;
/// The multipliers that finish each value of that sequence.
const FINISH: [u64; 2] = [0xbf58_476d_1ce4_e5b9, 0x94d0_49bb_1331_11eb];

/// A hash that depends on a seed. Two of the same seed give the same hash for the same input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Keyed {
    keys: [u64; 4],
}

/// The 128-bit product of two words, its halves joined with XOR.
#[inline]
#[expect(
    clippy::cast_possible_truncation,
    reason = "the low and the high half of the product are taken apart on purpose"
)]
fn fold(a: u64, b: u64) -> u64 {
    let product = u128::from(a) * u128::from(b);
    (product as u64) ^ ((product >> u64::BITS) as u64)
}

/// The two halves of sixteen bytes, as words.
#[inline]
#[expect(
    clippy::cast_possible_truncation,
    reason = "the low and the high half of the sixteen bytes are taken apart on purpose"
)]
fn halves(bytes: [u8; 16]) -> (u64, u64) {
    let both = u128::from_le_bytes(bytes);
    (both as u64, (both >> u64::BITS) as u64)
}

/// The length of an input as a word. A length is never wider than the 64 bits of a word on the node's platforms.
#[inline]
fn length(data: &[u8]) -> u64 {
    data.len() as u64
}

impl Keyed {
    /// The hash of a seed.
    #[must_use]
    pub fn new(seed: u64) -> Keyed {
        let mut state = seed;
        let keys = std::array::from_fn(|_| {
            state = state.wrapping_add(GOLDEN);
            let mut key = state;
            key = (key ^ (key >> 30)).wrapping_mul(FINISH[0]);
            key = (key ^ (key >> 27)).wrapping_mul(FINISH[1]);
            // A multiplier must be odd, or the low bit of what it multiplies would be lost.
            (key ^ (key >> 31)) | 1
        });
        Keyed { keys }
    }

    /// The hash of a word.
    #[inline]
    #[must_use]
    pub fn word(&self, value: u64) -> u64 {
        let [k0, k1, k2, k3] = self.keys;
        fold(fold(value ^ k0, k1) ^ k2, k3)
    }

    /// The hash of two words in their order: the way a key of several columns is hashed, the hash of the columns
    /// before as the first and the next column as the second.
    #[inline]
    #[must_use]
    pub fn pair(&self, first: u64, second: u64) -> u64 {
        let [k0, k1, k2, k3] = self.keys;
        fold(fold(first ^ k0, second ^ k1) ^ k2, k3)
    }

    /// The hash of a run of bytes. Its length is part of the hash.
    #[must_use]
    pub fn bytes(&self, data: &[u8]) -> u64 {
        let [k0, k1, k2, k3] = self.keys;
        let mut state = k2 ^ length(data);
        let mut rest = data;
        // Sixteen bytes at a time, and the last one to sixteen bytes apart, to end every input the same way.
        while let Some((chunk, after)) = rest.split_first_chunk::<16>() {
            if after.is_empty() {
                break;
            }
            let (low, high) = halves(*chunk);
            state = fold(low ^ k0, high ^ state);
            rest = after;
        }
        let (low, high) = Self::last(data);
        state = fold(low ^ k1, high ^ state);
        fold(state ^ length(data), k3)
    }

    /// The last bytes of an input as two words: its last sixteen bytes when it has them, which may repeat bytes
    /// already hashed, and otherwise every byte it has.
    #[inline]
    fn last(data: &[u8]) -> (u64, u64) {
        if let Some(chunk) = data.last_chunk::<16>() {
            return halves(*chunk);
        }
        if let (Some(first), Some(last)) = (data.first_chunk::<8>(), data.last_chunk::<8>()) {
            return (u64::from_le_bytes(*first), u64::from_le_bytes(*last));
        }
        if let (Some(first), Some(last)) = (data.first_chunk::<4>(), data.last_chunk::<4>()) {
            return (u64::from(u32::from_le_bytes(*first)), u64::from(u32::from_le_bytes(*last)));
        }
        match data {
            [] => (0, 0),
            [first, .., last] => {
                (u64::from(*first), u64::from(data[data.len() / 2]) << 8 | u64::from(*last))
            }
            [only] => (u64::from(*only), u64::from(*only) << 8 | u64::from(*only)),
        }
    }
}
