//! The keyed hash of the hash tables (025 FR-011, D-201): it depends on its seed, every bit of the input reaches
//! every bit of the output, and keys that differ little or follow one another spread over a table as random ones do.

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, Hash, Hasher};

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

#[test]
fn the_standard_collections_hash_their_keys_with_it() {
    let (keyed, other) = (Keyed::new(21), Keyed::new(22));
    assert_eq!(keyed.hash_one(7_u64), keyed.hash_one(7_u64));
    assert_ne!(keyed.hash_one(7_u64), other.hash_one(7_u64), "the seed is in the hash");
    assert_ne!(keyed.hash_one(7_u64), keyed.hash_one(8_u64));
    assert_ne!(
        keyed.hash_one((1_u64, 2_u64)),
        keyed.hash_one((2_u64, 1_u64)),
        "the order of the parts is in the hash"
    );
    assert_ne!(
        keyed.hash_one(("ab", "c")),
        keyed.hash_one(("a", "bc")),
        "where a text ends is in the hash"
    );
    assert_ne!(
        keyed.hash_one(0_u8),
        keyed.hash_one((0_u8, 0_u8)),
        "how many parts there are is in the hash"
    );
    assert_ne!(
        keyed.hash_one(1_u128 << 64),
        keyed.hash_one(1_u128),
        "both halves of a wide number are in the hash"
    );

    let mut squares = HashMap::with_hasher(keyed);
    for key in 0..10_000_u64 {
        squares.insert(key.to_string(), key * key);
    }
    assert_eq!(squares.len(), 10_000);
    assert!((0..10_000_u64).all(|key| squares.get(&key.to_string()) == Some(&(key * key))));
    assert_eq!(squares.get("10000"), None);
    let mut seen = HashSet::with_hasher(keyed);
    seen.extend((0..1_000_u64).chain(0..1_000));
    assert_eq!(seen.len(), 1_000);
}

#[test]
fn a_value_fed_in_pieces_hashes_as_the_pieces_in_their_order() {
    let keyed = Keyed::new(5);
    let mut pieces = keyed.build_hasher();
    pieces.write_u32(1);
    pieces.write_u64(2);
    pieces.write(b"three");
    let mut same = keyed.build_hasher();
    (1_u32, 2_u64).hash(&mut same);
    same.write(b"three");
    assert_eq!(pieces.finish(), same.finish());
    let mut turned = keyed.build_hasher();
    turned.write_u64(2);
    turned.write_u32(1);
    turned.write(b"three");
    assert_ne!(pieces.finish(), turned.finish());
    assert_eq!(pieces.finish(), pieces.finish(), "asking for the hash does not change it");
    assert_ne!(keyed.build_hasher().finish(), pieces.finish());
}

#[test]
fn keys_of_the_standard_collections_spread_as_random_ones_do() {
    let keyed = Keyed::new(0x00c0_ffee);
    let keys = 0..(BUCKETS as u64 * 128);
    assert_spread("consecutive numbers", keys.clone().map(|key| keyed.hash_one(key)));
    assert_spread(
        "consecutive small numbers",
        keys.clone().map(|key| keyed.hash_one(u32::try_from(key).expect("a count of the tests"))),
    );
    assert_spread("multiples of 1024", keys.clone().map(|key| keyed.hash_one(key * 1_024)));
    assert_spread("numbers as text", keys.clone().map(|key| keyed.hash_one(key.to_string())));
    assert_spread(
        "a pair of a small and a large part",
        keys.clone().map(|key| keyed.hash_one((key % 7, key))),
    );
    assert_spread("a text and a number", keys.clone().map(|key| keyed.hash_one(("field", key))));
    // The seven high bits a table of the standard library keeps of each hash, by its own shift.
    let mut slots = [0_usize; 128];
    for key in keys {
        slots[index(keyed.hash_one(key) >> 57)] += 1;
    }
    assert!(chi_square(&slots) < 127.0 + 6.0 * 16.0, "{}", chi_square(&slots));
}

#[test]
fn a_value_hashed_after_the_columns_before_it_depends_on_both_and_on_their_order() {
    let keyed = Keyed::new(5);
    let after = |before: u64, value: u64| {
        let mut hasher = keyed.hasher_from(before);
        hasher.write_u64(value);
        hasher.finish()
    };
    let (first, second) = (keyed.hash_one(41_u64), keyed.hash_one(42_u64));
    assert_eq!(after(first, 7), after(first, 7));
    assert_ne!(after(first, 7), after(second, 7), "the columns before are in the hash");
    assert_ne!(after(first, 7), after(first, 8), "the value is in the hash");
    assert_ne!(
        after(first, 7),
        after(keyed.hash_one(7_u64), 41),
        "the order of the columns is in the hash"
    );
    assert_eq!(keyed.hasher_from(0).finish(), keyed.build_hasher().finish());
    assert_ne!(keyed.hasher_from(1).finish(), keyed.hasher_from(2).finish());
}

/// The hash of a run of bytes fed to a hasher at once.
fn fed(keyed: &Keyed, bytes: &[u8]) -> u64 {
    let mut hasher = keyed.build_hasher();
    hasher.write(bytes);
    hasher.finish()
}

#[test]
fn every_byte_of_a_run_fed_at_once_and_its_length_are_in_the_hash() {
    let keyed = Keyed::new(31);
    let mut seen = HashSet::new();
    for length in 0..=130_usize {
        let run: Vec<u8> = (0..length).map(|place| (place * 7 + 3).to_le_bytes()[0]).collect();
        assert!(seen.insert(fed(&keyed, &run)), "{length} bytes repeat the hash of another length");
        assert!(
            seen.insert(fed(&keyed, &vec![0; length])) || length == 0,
            "{length} zeros repeat a hash"
        );
        for place in 0..length {
            let mut other = run.clone();
            other[place] ^= 0x40;
            assert_ne!(
                fed(&keyed, &run),
                fed(&keyed, &other),
                "byte {place} of {length} is not in the hash"
            );
        }
    }
    assert_ne!(fed(&keyed, b"same"), fed(&Keyed::new(32), b"same"), "the seed is in the hash");
}

#[test]
fn what_was_fed_before_a_run_of_bytes_is_in_the_hash() {
    let keyed = Keyed::new(31);
    let with = |feed: &dyn Fn(&mut teseladb_hash::KeyedHasher)| {
        let mut hasher = keyed.build_hasher();
        feed(&mut hasher);
        hasher.write(b"a run of bytes of some length");
        hasher.finish()
    };
    let alone = with(&|_| ());
    let hashes = [
        alone,
        with(&|hasher| hasher.write_u8(0)),
        with(&|hasher| hasher.write_u8(1)),
        with(&|hasher| hasher.write_u16(0)),
        with(&|hasher| hasher.write_u64(0)),
        with(&|hasher| hasher.write_u128(0)),
        with(&|hasher| {
            hasher.write_u64(0);
            hasher.write_u8(0);
        }),
        with(&|hasher| hasher.write(b"")),
        with(&|hasher| hasher.write(b"another run")),
    ];
    let distinct: HashSet<u64> = hashes.iter().copied().collect();
    assert_eq!(distinct.len(), hashes.len(), "{hashes:x?}");
}

#[test]
fn rows_of_several_columns_and_texts_that_share_a_long_start_spread_as_random_ones_do() {
    let keyed = Keyed::new(0x00c0_ffee);
    let keys = 0..(BUCKETS as u64 * 128);
    let chained = |first: u64, second: u64| {
        let mut hasher = keyed.hasher_from(keyed.hash_one(first));
        hasher.write_u64(second);
        hasher.finish()
    };
    assert_spread("a small column and a count", keys.clone().map(|key| chained(key % 7, key)));
    assert_spread("a count and a small column", keys.clone().map(|key| chained(key, key % 7)));
    assert_spread(
        "texts of one long start and a count",
        keys.clone().map(|key| {
            keyed.hash_one(format!("database/collection/field/subfield/another/{key:08}"))
        }),
    );
    assert_spread(
        "texts of a count and one long end",
        keys.clone().map(|key| {
            keyed.hash_one(format!("{key:08}/database/collection/field/subfield/another"))
        }),
    );
    assert_spread(
        "runs of bytes with their length before",
        keys.clone().map(|key| keyed.hash_one(key.to_le_bytes().as_slice())),
    );
    assert_spread(
        "small numbers of one byte each",
        keys.clone().map(|key| {
            let [low, middle, high, ..] = key.to_le_bytes();
            keyed.hash_one((middle, low, high))
        }),
    );
    assert_spread(
        "numbers that differ in their high bits",
        keys.clone().map(|key| keyed.hash_one(key << 47)),
    );
    // Texts of nine to sixteen bytes are two words: one that varies little next to one that counts, both ways.
    assert_spread(
        "a count and a short end",
        keys.clone().map(|key| keyed.hash_one(format!("{key:08}-{}", key % 7))),
    );
    assert_spread(
        "a short start and a count",
        keys.clone().map(|key| keyed.hash_one(format!("{}-{key:010}", key % 7))),
    );
    assert_spread(
        "a word and a count",
        keys.clone().map(|key| keyed.hash_one(format!("columna-{key}"))),
    );
    assert_spread(
        "texts of every length up to sixteen",
        keys.clone().map(|key| {
            keyed.hash_one("0123456789abcdef"[..(key % 17) as usize].to_string() + &key.to_string())
        }),
    );
    // A wide number whose halves vary as those of a short text kept in place do: its length and start, and the rest.
    assert_spread(
        "wide numbers of two parts",
        keys.clone().map(|key| keyed.hash_one((u128::from(key) << 64) | u128::from(key % 5 + 8))),
    );
    assert_spread("wide numbers", keys.map(|key| keyed.hash_one(u128::from(key) << 60)));
}

/// The chi-square of the hashes over the buckets of five low bits and five bits from `shift`, taken together: the
/// two parts of a hash a table or a sketch reads as one choice and another must not depend on each other.
fn joint(hashes: impl Iterator<Item = u64>, shift: u32) -> f64 {
    let mut counts = vec![0_usize; BUCKETS];
    for hash in hashes {
        counts[index((hash & 31) | ((hash >> shift) & 31) << 5)] += 1;
    }
    chi_square(&counts)
}

#[test]
fn the_low_and_the_high_bits_of_the_hash_of_consecutive_numbers_do_not_depend_on_each_other() {
    // A sketch of distinct values takes a register from the low bits of a hash and counts the trailing zeros of
    // the bits above them; a table takes a bucket from some bits and a mark from others. Consecutive numbers must
    // fill the pairs of the two as random hashes do, under every seed, the seed zero among them.
    for seed in [0, 1, 0x00c0_ffee, u64::MAX] {
        let keyed = Keyed::new(seed);
        let keys = 0..(BUCKETS as u64 * 128);
        for shift in [5, 14, 32, 59] {
            for (name, hashes) in [
                ("numbers", keys.clone().map(|key| keyed.hash_one(key)).collect::<Vec<_>>()),
                (
                    "signed numbers",
                    keys.clone().map(|key| keyed.hash_one(key.cast_signed() - 50_000)).collect(),
                ),
                (
                    "small numbers",
                    keys.clone()
                        .map(|key| {
                            keyed.hash_one(u32::try_from(key).expect("a count of the tests"))
                        })
                        .collect(),
                ),
                (
                    "numbers as text",
                    keys.clone().map(|key| keyed.hash_one(key.to_string())).collect(),
                ),
                (
                    "numbers as eight bytes",
                    keys.clone().map(|key| fed(&keyed, &key.to_le_bytes())).collect(),
                ),
                (
                    "pairs of numbers",
                    keys.clone().map(|key| keyed.hash_one((key % 7, key))).collect(),
                ),
            ] {
                let chi = joint(hashes.iter().copied(), shift);
                assert!(
                    chi < MOST_CHI_SQUARE,
                    "{name}, seed {seed:#x}, bits 0-4 with {shift}-{}: chi-square {chi:.0}",
                    shift + 4
                );
            }
        }
    }
}

#[test]
fn a_count_of_distinct_consecutive_numbers_from_their_hashes_is_close() {
    // The estimate of a sketch of 16,384 registers over the hashes of 10,000 consecutive numbers: its relative
    // error is about 0.8 %, so a twentieth is far outside what a fair hash gives.
    for seed in [0, 1, 0x00c0_ffee] {
        let keyed = Keyed::new(seed);
        let mut registers = vec![0_u8; 1 << 14];
        for key in 0..10_000_i64 {
            let hash = keyed.hash_one(key);
            let rank = ((hash >> 14) | (1 << 50)).trailing_zeros() + 1;
            let register = &mut registers[index(hash & ((1 << 14) - 1))];
            *register = (*register).max(u8::try_from(rank).expect("at most 51 zeros and one"));
        }
        let m = real(registers.len());
        let empty = real(registers.len() - registers.iter().filter(|rank| **rank > 0).count());
        // With this many registers for so few values the linear count is the estimate.
        let estimate = m * (m / empty).ln();
        assert!((9_500.0..=10_500.0).contains(&estimate), "seed {seed:#x}: {estimate:.0}");
    }
}

/// A table whose seed is fixed has its keys when the program is built.
const FIXED: Keyed = Keyed::new(9);

#[test]
fn a_hash_of_a_fixed_seed_is_a_constant() {
    assert_eq!(FIXED, Keyed::new(9));
    assert_eq!(FIXED.word(1), Keyed::new(9).word(1));
}
