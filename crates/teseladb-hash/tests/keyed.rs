//! The keyed hash of the hash tables (025 FR-011, D-201): it depends on its seed, every bit of the input reaches
//! every bit of the output, and keys that differ little or follow one another spread over a table as random ones do.

use teseladb_hash::Keyed;
use teseladb_types::Rng;

/// The inputs each statistic is taken over.
const SAMPLES: usize = 2_000;
/// How many deviations from a half the share of flips may be. A test looks at up to half a million shares, and one
/// of a fair coin is this far from a half once in five hundred million.
const DEVIATIONS: f64 = 6.0;
/// The buckets of the spread tests, and the largest chi-square their counts may give: its mean is the buckets minus
/// one and its deviation the root of twice that, so this is six deviations over the mean.
const BUCKETS: usize = 1_024;
const MOST_CHI_SQUARE: f64 = 1_023.0 + 6.0 * 45.3;

/// A count of the tests as a real number: none of them passes the 32 bits a double holds exactly.
fn real(count: usize) -> f64 {
    f64::from(u32::try_from(count).expect("a count of the tests"))
}

/// A hash reduced to a few bits, as an index.
fn index(reduced: u64) -> usize {
    usize::try_from(reduced).expect("a few bits of a hash")
}

fn chi_square(counts: &[usize]) -> f64 {
    let expected = real(counts.iter().sum()) / real(counts.len());
    counts.iter().map(|count| (real(*count) - expected).powi(2) / expected).sum()
}

/// The chi-square of the hashes over the buckets, taken from their low bits and from their high bits.
fn spread(hashes: impl Iterator<Item = u64> + Clone) -> (f64, f64) {
    let (mut low, mut high) = (vec![0_usize; BUCKETS], vec![0_usize; BUCKETS]);
    for hash in hashes {
        low[index(hash % BUCKETS as u64)] += 1;
        high[index(hash >> (u64::BITS - BUCKETS.trailing_zeros()))] += 1;
    }
    (chi_square(&low), chi_square(&high))
}

fn assert_spread(name: &str, hashes: impl Iterator<Item = u64> + Clone) {
    let (low, high) = spread(hashes);
    assert!(
        low < MOST_CHI_SQUARE && high < MOST_CHI_SQUARE,
        "{name}: chi-square {low:.0} low, {high:.0} high"
    );
}

/// For each bit of the input and each of the output, the share of the samples in which flipping the first flips
/// the second: the smallest and the largest of them all.
fn avalanche(bits: usize, hash: impl Fn(&[u8]) -> u64) -> (f64, f64) {
    let mut rng = Rng::new(0x5eed);
    let mut flips = vec![[0_u32; 64]; bits];
    for _ in 0..SAMPLES {
        let mut input: Vec<u8> =
            (0..bits.div_ceil(8)).map(|_| rng.next_u64().to_le_bytes()[0]).collect();
        let before = hash(&input);
        for (bit, counts) in flips.iter_mut().enumerate() {
            input[bit / 8] ^= 1 << (bit % 8);
            let changed = before ^ hash(&input);
            input[bit / 8] ^= 1 << (bit % 8);
            for (out, count) in counts.iter_mut().enumerate() {
                *count += u32::from(changed >> out & 1 == 1);
            }
        }
    }
    let shares = flips.iter().flatten().map(|count| f64::from(*count) / real(SAMPLES));
    shares.fold((1.0, 0.0), |(least, most), share| (share.min(least), share.max(most)))
}

/// The shares of flips a fair coin gives over the samples. An input of few bits has few values to sample: one byte
/// has 128 pairs that differ in a given bit, and a share over them is as coarse as that.
fn fair(bits: usize) -> std::ops::RangeInclusive<f64> {
    let pairs = if bits <= 12 { SAMPLES.min(1 << (bits - 1)) } else { SAMPLES };
    let deviation = 0.5 / real(pairs).sqrt();
    (0.5 - DEVIATIONS * deviation)..=(0.5 + DEVIATIONS * deviation)
}

fn assert_avalanche(name: &str, bits: usize, hash: impl Fn(&[u8]) -> u64) {
    let (least, most) = avalanche(bits, hash);
    let fair = fair(bits);
    assert!(
        fair.contains(&least) && fair.contains(&most),
        "{name}: a flip changes a bit in {least:.3} to {most:.3}"
    );
}

fn word_of(bytes: &[u8]) -> u64 {
    u64::from_le_bytes(bytes.try_into().expect("eight bytes"))
}

#[test]
fn the_same_seed_gives_the_same_hash_and_another_seed_another() {
    let (one, same, other) = (Keyed::new(7), Keyed::new(7), Keyed::new(8));
    for value in [0, 1, u64::MAX, 0xdead_beef] {
        assert_eq!(one.word(value), same.word(value));
        assert_ne!(one.word(value), other.word(value));
        assert_eq!(one.bytes(&value.to_le_bytes()), same.bytes(&value.to_le_bytes()));
        assert_ne!(one.bytes(&value.to_le_bytes()), other.bytes(&value.to_le_bytes()));
        assert_eq!(one.pair(value, 3), same.pair(value, 3));
        assert_ne!(one.pair(value, 3), other.pair(value, 3));
    }
}

#[test]
fn every_bit_of_a_word_reaches_every_bit_of_its_hash() {
    for seed in [0, 1, 0x9e37_79b9_7f4a_7c15, u64::MAX] {
        let keyed = Keyed::new(seed);
        assert_avalanche(&format!("word, seed {seed:#x}"), 64, |bytes| keyed.word(word_of(bytes)));
    }
}

#[test]
fn every_bit_of_a_text_reaches_every_bit_of_its_hash() {
    let keyed = Keyed::new(42);
    for length in [1, 2, 3, 4, 7, 8, 9, 15, 16, 17, 31, 32, 33, 48, 70] {
        assert_avalanche(&format!("{length} bytes"), length * 8, |bytes| keyed.bytes(bytes));
    }
}

#[test]
fn every_bit_of_the_two_halves_of_a_pair_reaches_every_bit_of_its_hash() {
    let keyed = Keyed::new(42);
    assert_avalanche("pair", 128, |bytes| keyed.pair(word_of(&bytes[..8]), word_of(&bytes[8..])));
}

#[test]
fn keys_that_follow_one_another_spread_as_random_ones_do() {
    let keyed = Keyed::new(0x00c0_ffee);
    let keys = 0..(BUCKETS as u64 * 128);
    assert_spread("consecutive words", keys.clone().map(|key| keyed.word(key)));
    assert_spread(
        "words of one high bit and a count",
        keys.clone().map(|key| keyed.word(key << 32)),
    );
    assert_spread("multiples of 1024", keys.clone().map(|key| keyed.word(key * 1_024)));
    assert_spread(
        "consecutive numbers as text",
        keys.clone().map(|key| keyed.bytes(key.to_string().as_bytes())),
    );
    assert_spread(
        "a long prefix and a count",
        keys.clone().map(|key| keyed.bytes(format!("collection/field/{key:08}").as_bytes())),
    );
    assert_spread("pairs of a small and a large part", keys.map(|key| keyed.pair(key % 7, key)));
}

#[test]
fn the_seven_bits_of_a_slot_spread_too() {
    // A table takes the low seven bits of a hash as the mark of its slot and the bits above them as its position.
    let keyed = Keyed::new(1);
    let mut marks = [0_usize; 128];
    let mut positions = vec![0_usize; BUCKETS];
    for key in 0..(BUCKETS as u64 * 128) {
        let hash = keyed.word(key);
        marks[index(hash & 127)] += 1;
        positions[index((hash >> 7) % BUCKETS as u64)] += 1;
    }
    assert!(chi_square(&marks) < 127.0 + 6.0 * 16.0, "marks: {:.0}", chi_square(&marks));
    assert!(chi_square(&positions) < MOST_CHI_SQUARE, "positions: {:.0}", chi_square(&positions));
}

#[test]
fn a_text_and_its_length_are_both_in_the_hash() {
    let keyed = Keyed::new(3);
    let mut seen = std::collections::BTreeSet::new();
    for length in 0..=96 {
        assert!(seen.insert(keyed.bytes(&vec![0_u8; length])), "{length} zero bytes repeat a hash");
        for position in 0..length {
            let mut text = vec![0_u8; length];
            text[position] = 1;
            assert!(
                seen.insert(keyed.bytes(&text)),
                "{length} bytes with a one at {position} repeat a hash"
            );
        }
    }
}

#[test]
fn the_order_of_a_pair_is_in_its_hash() {
    let keyed = Keyed::new(3);
    for (first, second) in [(1, 2), (0, 1), (u64::MAX, 0), (5, 5 << 32)] {
        assert_ne!(keyed.pair(first, second), keyed.pair(second, first));
    }
    assert_ne!(keyed.pair(keyed.pair(1, 2), 3), keyed.pair(1, keyed.pair(2, 3)));
}

#[test]
fn keys_that_share_a_bucket_under_one_seed_do_not_under_another() {
    let (one, other) = (Keyed::new(11), Keyed::new(12));
    let keys = 0..(BUCKETS as u64 * 64);
    let together = keys
        .filter(|key| one.word(*key) % BUCKETS as u64 == other.word(*key) % BUCKETS as u64)
        .count();
    // One key in 1,024 lands in the same bucket under both by chance: 64 of them, give or take.
    assert!((20..120).contains(&together), "{together}");
}
