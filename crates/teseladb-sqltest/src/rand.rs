//! The random values of this crate's tests, from the node's own generator.
//!
//! The tests brought with the code were written against a generator of another crate. This gives them the calls
//! they make over `teseladb_types::Rng`, and always from a fixed seed: a test that fails is run again with the
//! same values.

use std::ops::{Range, RangeInclusive};

use teseladb_types::Rng;

/// The seed of a generator a test asks for without giving one.
const SEED: u64 = 0x9e37_79b9_7f4a_7c15;

/// A generator of the values a test draws.
pub struct StdRng(Rng);

/// A generator from the fixed seed.
pub fn rng() -> StdRng {
    StdRng::seed_from_u64(SEED)
}

impl StdRng {
    /// A generator that gives the same values for the same seed.
    pub fn seed_from_u64(seed: u64) -> Self {
        Self(Rng::new(seed))
    }

    /// Any value of a type.
    pub fn random<T: Random>(&mut self) -> T {
        T::random(&mut self.0)
    }

    /// `true` with the probability given, from 0 to 1.
    pub fn random_bool(&mut self, probability: f64) -> bool {
        assert!((0.0..=1.0).contains(&probability), "{probability} is not a probability");
        unit(&mut self.0) < probability
    }

    /// A letter or a digit of ASCII, each as likely as another.
    pub fn alphanumeric(&mut self) -> u8 {
        const SYMBOLS: &[u8; 62] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
        SYMBOLS[self.random_range(0..SYMBOLS.len())]
    }

    /// A value of a range, each as likely as another.
    pub fn random_range<T, R: Bounds<T>>(&mut self, range: R) -> T {
        range.draw(&mut self.0)
    }

    /// The next 32 bits.
    pub fn next_u32(&mut self) -> u32 {
        self.0.next_u32()
    }

    /// Fills a slice with random bytes.
    pub fn fill_bytes(&mut self, bytes: &mut [u8]) {
        for chunk in bytes.chunks_mut(8) {
            let value = self.0.next_u64().to_le_bytes();
            chunk.copy_from_slice(&value[..chunk.len()]);
        }
    }
}

/// A list a test puts in a random order.
pub trait SliceRandom {
    /// Leaves the items in an order drawn from the generator, each order as likely as another.
    fn shuffle(&mut self, rng: &mut StdRng);
}

impl<T> SliceRandom for [T] {
    fn shuffle(&mut self, rng: &mut StdRng) {
        // Each place, from the last, takes one of the items up to it.
        for last in (1..self.len()).rev() {
            self.swap(last, rng.random_range(0..=last));
        }
    }
}

/// A float in `[0, 1)` with the 53 bits a double holds.
fn unit(rng: &mut Rng) -> f64 {
    (rng.next_u64() >> 11) as f64 / (1_u64 << 53) as f64
}

/// A type a test draws any value of.
pub trait Random {
    /// Any value of the type, each as likely as another.
    fn random(rng: &mut Rng) -> Self;
}

impl Random for bool {
    fn random(rng: &mut Rng) -> Self {
        rng.next_u64() >> 63 == 1
    }
}

macro_rules! random_integer {
    ($($native:ty),+) => {
        $(impl Random for $native {
            fn random(rng: &mut Rng) -> Self {
                // The high bits, which are the best of the generator.
                (rng.next_u64() >> (64 - <$native>::BITS)) as $native
            }
        })+
    };
}

random_integer!(u8, u16, u32, u64, usize, i8, i16, i32, i64);

/// A float from zero up to one, without the one: as many of the high bits of the generator as its mantissa has.
impl Random for f64 {
    fn random(rng: &mut Rng) -> Self {
        (rng.next_u64() >> 11) as f64 / (1_u64 << 53) as f64
    }
}

impl Random for f32 {
    fn random(rng: &mut Rng) -> Self {
        (rng.next_u64() >> 40) as f32 / (1_u32 << 24) as f32
    }
}

impl<A: Random, B: Random> Random for (A, B) {
    fn random(rng: &mut Rng) -> Self {
        (A::random(rng), B::random(rng))
    }
}

impl<T: Random, const N: usize> Random for [T; N] {
    fn random(rng: &mut Rng) -> Self {
        std::array::from_fn(|_| T::random(rng))
    }
}

/// A range a test draws a value of.
pub trait Bounds<T> {
    /// A value of the range, each as likely as another.
    fn draw(self, rng: &mut Rng) -> T;
}

impl<T: Uniform> Bounds<T> for Range<T> {
    fn draw(self, rng: &mut Rng) -> T {
        T::between(self.start, self.end, false, rng)
    }
}

impl<T: Uniform> Bounds<T> for RangeInclusive<T> {
    fn draw(self, rng: &mut Rng) -> T {
        let (start, end) = self.into_inner();
        T::between(start, end, true, rng)
    }
}

/// A type whose values between two bounds a test draws, each as likely as another.
pub trait Uniform: Sized {
    /// A value from `start` to `end`, which is one of them only when `inclusive`.
    fn between(start: Self, end: Self, inclusive: bool, rng: &mut Rng) -> Self;
}

macro_rules! uniform_integer {
    ($($native:ty),+) => {
        $(impl Uniform for $native {
            fn between(start: Self, end: Self, inclusive: bool, rng: &mut Rng) -> Self {
                assert!(start < end || (inclusive && start == end), "an empty range");
                let span = (end as i128 - start as i128) as u64;
                let offset = match (inclusive, span) {
                    (true, u64::MAX) => rng.next_u64(),
                    (true, _) => rng.range(0, span + 1),
                    (false, _) => rng.range(0, span),
                };
                (start as i128 + i128::from(offset)) as $native
            }
        })+
    };
}

uniform_integer!(u8, u16, u32, u64, usize, i8, i16, i32, i64);

impl Uniform for f64 {
    fn between(start: Self, end: Self, inclusive: bool, rng: &mut Rng) -> Self {
        assert!(start < end || (inclusive && start == end), "an empty range");
        start + (end - start) * unit(rng)
    }
}

/// A character between two others. The tests draw from ranges of one script, which have no code point that is
/// not a character; a draw that lands on one is drawn again.
impl Uniform for char {
    fn between(start: Self, end: Self, inclusive: bool, rng: &mut Rng) -> Self {
        loop {
            let drawn = u32::between(u32::from(start), u32::from(end), inclusive, rng);
            if let Some(character) = char::from_u32(drawn) {
                return character;
            }
        }
    }
}

/// A span wider than the generator's 64 bits: two draws, reduced to the span. The values near its start are
/// more likely by less than one part in 2^64 of the span, which no test here can tell.
impl Uniform for i128 {
    fn between(start: Self, end: Self, inclusive: bool, rng: &mut Rng) -> Self {
        assert!(start < end || (inclusive && start == end), "an empty range");
        let drawn = u128::from(rng.next_u64()) << u64::BITS | u128::from(rng.next_u64());
        match (end.wrapping_sub(start) as u128).checked_add(u128::from(inclusive)) {
            Some(span) => start.wrapping_add((drawn % span) as i128),
            None => drawn as i128,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_character_of_a_range_is_inside_it_and_is_never_half_of_a_pair() {
        let mut rng = rng();

        for _ in 0..2_000 {
            let letter = rng.random_range('a'..='z');
            let any = rng.random_range('\u{d700}'..'\u{e100}');

            assert!(letter.is_ascii_lowercase());
            assert!(('\u{d700}'..'\u{e100}').contains(&any));
        }
    }

    #[test]
    fn the_same_seed_gives_the_same_values() {
        let (mut one, mut other) = (StdRng::seed_from_u64(7), StdRng::seed_from_u64(7));
        let drawn: Vec<u64> = (0..8).map(|_| one.random()).collect();
        assert_eq!(drawn, (0..8).map(|_| other.random()).collect::<Vec<u64>>());
        assert_ne!(drawn, (0..8).map(|_| rng().random()).collect::<Vec<u64>>());
    }

    #[test]
    fn a_value_of_a_range_is_inside_it_and_reaches_its_ends() {
        let mut rng = rng();
        let drawn: Vec<usize> = (0..2000).map(|_| rng.random_range(3..=6)).collect();
        assert!(drawn.iter().all(|v| (3..=6).contains(v)));
        assert!((3..=6).all(|v| drawn.contains(&v)));
        let drawn: Vec<i32> = (0..2000).map(|_| rng.random_range(-2..2)).collect();
        assert!(drawn.iter().all(|v| (-2..2).contains(v)) && (-2..2).all(|v| drawn.contains(&v)));
        assert!((0..2000).all(|_| (0.25..=0.75).contains(&rng.random_range(0.25..=0.75))));
        assert_eq!(rng.random_range(u64::MAX..=u64::MAX), u64::MAX);
        assert!((0..2000).all(|_| (0.25..0.75).contains(&rng.random_range(0.25..0.75))));
        let wide: Vec<i128> = (0..200).map(|_| rng.random_range(i128::MIN..i128::MAX)).collect();
        assert!(
            wide.iter().any(|v| *v < i128::from(i64::MIN))
                && wide.iter().any(|v| *v > i128::from(u64::MAX))
        );
        assert_ne!(rng.random::<[u64; 4]>(), rng.random::<[u64; 4]>());
        assert_ne!(rng.random::<(u64, bool)>().0, rng.random::<(u64, bool)>().0);
        let _: i128 = rng.random_range(i128::MIN..=i128::MAX);
        assert_eq!(rng.random_range(5_i128..=5), 5);
        assert_eq!(rng.random_range(2.5..=2.5), 2.5);
        let _: u64 = rng.random_range(0..=u64::MAX);
    }

    #[test]
    fn a_shuffled_list_keeps_its_items_in_another_order() {
        let mut rng = rng();
        let mut items: Vec<u32> = (0..200).collect();
        items.shuffle(&mut rng);
        assert_ne!(items, (0..200).collect::<Vec<u32>>());
        let mut sorted = items.clone();
        sorted.sort_unstable();
        assert_eq!(sorted, (0..200).collect::<Vec<u32>>());
        // Every item reaches the first place sooner or later.
        let mut first = std::collections::BTreeSet::new();
        for _ in 0..300 {
            let mut few = [0_u8, 1, 2, 3];
            few.shuffle(&mut rng);
            first.insert(few[0]);
        }
        assert_eq!(first.len(), 4);
        let mut none: [u8; 0] = [];
        none.shuffle(&mut rng);
        let mut one = [7_u8];
        one.shuffle(&mut rng);
        assert_eq!(one, [7]);
    }

    #[test]
    fn a_probability_is_kept() {
        let mut rng = rng();
        let hits = (0..10_000).filter(|_| rng.random_bool(0.25)).count();
        assert!((2_200..2_800).contains(&hits), "{hits}");
        assert!(!(0..100).any(|_| rng.random_bool(0.0)) && (0..100).all(|_| rng.random_bool(1.0)));
    }

    #[test]
    fn every_byte_of_a_slice_is_filled() {
        let mut bytes = [0_u8; 37];
        rng().fill_bytes(&mut bytes);
        assert!(bytes.iter().filter(|b| **b != 0).count() > 30);
        let small: Vec<u8> = (0..4000).map(|_| rng().random::<u8>()).collect();
        assert!(small.iter().all(|b| *b == small[0]));
        let mut one = rng();
        let spread: Vec<i8> = (0..4000).map(|_| one.random()).collect();
        assert!(spread.iter().any(|v| *v < 0) && spread.iter().any(|v| *v > 100));
        assert!((0..64).any(|_| one.random::<bool>()) && one.next_u32() != one.next_u32());
    }
    #[test]
    fn a_float_is_drawn_from_zero_up_to_one_without_the_one() {
        let mut rng = rng();
        let (mut least, mut most) = (1.0_f64, 0.0_f64);
        for _ in 0..2_000 {
            let (double, single): (f64, f32) = (rng.random(), rng.random());
            assert!(
                (0.0..1.0).contains(&double) && (0.0..1.0).contains(&single),
                "{double} {single}"
            );
            (least, most) = (least.min(double), most.max(double));
        }
        assert!(least < 0.01 && most > 0.99, "the draws reach both ends: {least} {most}");
    }
}
