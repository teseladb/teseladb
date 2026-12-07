//! Codes of one bit per dimension kept packed (026 FR-094): 64 dimensions per `u64` word, dimension `i` in bit
//! `i % 64` of word `i / 64`, the bits past the last dimension zero. The binary quantization keeps the signs of a
//! vector this way and RaBitQ the signs of its rotated vector; both compare codes with a population count over
//! the words, which the compiler lowers to the processor's own instruction where it has one.

/// Dimensions per word.
pub const WORD_BITS: usize = 64;

/// The words that hold `bits` bits.
pub fn words_for(bits: usize) -> usize {
    bits.div_ceil(WORD_BITS)
}

/// The words of the bits `set` gives, in order, `bits` of them.
pub fn pack(bits: usize, set: impl Fn(usize) -> bool) -> Vec<u64> {
    let mut words = vec![0u64; words_for(bits)];
    for i in (0..bits).filter(|&i| set(i)) {
        words[i / WORD_BITS] |= 1 << (i % WORD_BITS);
    }
    words
}

/// Whether bit `i` of `words` is set.
pub fn bit(words: &[u64], i: usize) -> bool {
    words.get(i / WORD_BITS).is_some_and(|w| w >> (i % WORD_BITS) & 1 == 1)
}

/// The set bits of `words`.
pub fn ones(words: &[u64]) -> u32 {
    words.iter().map(|w| w.count_ones()).sum()
}

/// The set bits of `a & b`.
pub fn ones_and(a: &[u64], b: &[u64]) -> u32 {
    a.iter().zip(b).map(|(x, y)| (x & y).count_ones()).sum()
}

/// The sign bits of a vector, as the binary quantization keeps them: bit `i` set when component `i` is above 0.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Signs {
    len: u32,
    words: Vec<u64>,
}

impl Signs {
    /// The signs of `v`.
    pub fn of(v: &[f32]) -> Signs {
        Signs { len: v.len() as u32, words: pack(v.len(), |i| v[i] > 0.0) }
    }

    /// The signs of `len` dimensions in `words`, or none when the words are not as many as `len` needs or a bit
    /// past the last dimension is set.
    pub fn from_words(len: u32, words: Vec<u64>) -> Option<Signs> {
        let len_usize = len as usize;
        let tail = len_usize % WORD_BITS;
        let clean = match (words.last(), tail) {
            (Some(&last), t) if t > 0 => last >> t == 0,
            _ => true,
        };
        (words.len() == words_for(len_usize) && clean).then_some(Signs { len, words })
    }

    /// The dimensions.
    pub fn len(&self) -> usize {
        self.len as usize
    }

    /// Whether it has no dimensions.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The words.
    pub fn words(&self) -> &[u64] {
        &self.words
    }

    /// The dimensions whose signs differ, over the dimensions both have.
    pub fn hamming(&self, other: &Signs) -> u32 {
        let common = self.len.min(other.len) as usize;
        let (full, tail) = (common / WORD_BITS, common % WORD_BITS);
        let pairs = self.words.iter().zip(&other.words);
        let mut differ: u32 = pairs.clone().take(full).map(|(a, b)| (a ^ b).count_ones()).sum();
        if tail > 0 {
            let (a, b) = (self.words[full], other.words[full]);
            differ += ((a ^ b) & ((1u64 << tail) - 1)).count_ones();
        }
        differ
    }

    /// `−‖a − b‖²` of the `±1` vectors of the signs, what the graph compares them by: four for each dimension
    /// whose signs differ, exact in `f32` up to 2²² dimensions.
    pub fn nearness(&self, other: &Signs) -> f32 {
        -4.0 * self.hamming(other) as f32
    }

    /// The `±1` components of the signs.
    pub fn to_floats(&self) -> Vec<f32> {
        (0..self.len()).map(|i| if bit(&self.words, i) { 1.0 } else { -1.0 }).collect()
    }

    /// The bytes of a section: the `u32` dimensions, then the words.
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.len.to_le_bytes());
        self.words.iter().for_each(|w| out.extend_from_slice(&w.to_le_bytes()));
    }

    /// The bytes the signs take in memory past their header.
    pub fn heap_bytes(dims: usize) -> usize {
        words_for(dims) * std::mem::size_of::<u64>()
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;
    use crate::vector::squared_distance;

    fn floats(n: usize, seed: u64) -> Vec<f32> {
        (0..n as u64)
            .map(|i| {
                let z = (seed ^ i).wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(17);
                ((z >> 40) as f32 / (1u64 << 23) as f32) - 1.0
            })
            .collect()
    }

    /// The `±1` vector of the binary quantization as it was kept before the codes were packed.
    fn unpacked(v: &[f32]) -> Vec<f32> {
        v.iter().map(|&x| if x > 0.0 { 1.0 } else { -1.0 }).collect()
    }

    #[test]
    fn the_packed_distance_equals_the_unpacked_one_bit_for_bit() {
        for dims in [1, 7, 63, 64, 65, 128, 300, 1536] {
            for seed in 0..20u64 {
                let (a, b) = (floats(dims, seed), floats(dims, seed + 1000));
                let want = -squared_distance(&unpacked(&a), &unpacked(&b));
                let got = Signs::of(&a).nearness(&Signs::of(&b));
                assert_eq!(got.to_bits(), want.to_bits(), "{dims} dimensions, seed {seed}");
                assert_eq!(Signs::of(&a).to_floats(), unpacked(&a));
            }
        }
        // Zero, a negative zero and a value that is not a number have the sign bit clear, as -1 before.
        let odd = Signs::of(&[0.0, -0.0, f32::NAN, 2.0]);
        assert_eq!(odd.to_floats(), [-1.0, -1.0, -1.0, 1.0]);
    }

    #[test]
    fn signs_of_other_lengths_compare_over_the_dimensions_both_have() {
        let (a, b) = (floats(70, 1), floats(130, 2));
        let want = -squared_distance(&unpacked(&a), &unpacked(&b[..70]));
        assert_eq!(Signs::of(&a).nearness(&Signs::of(&b)).to_bits(), want.to_bits());
    }

    #[test]
    fn words_round_trip_and_reject_stray_bits() {
        let s = Signs::of(&floats(100, 3));
        assert_eq!(s.words().len(), 2);
        assert_eq!(Signs::from_words(100, s.words().to_vec()), Some(s.clone()));
        assert_eq!(Signs::from_words(100, vec![0; 1]), None);
        assert_eq!(Signs::from_words(100, vec![0, 1 << 40]), None);
        assert_eq!(Signs::from_words(128, vec![u64::MAX; 2]).map(|s| s.len()), Some(128));
        assert_eq!(ones(&[0b1011, 1]), 4);
        assert_eq!(ones_and(&[0b1011], &[0b0110]), 1);
        assert!(bit(&[0b100], 2) && !bit(&[0b100], 1) && !bit(&[0b100], 64));
    }
}
