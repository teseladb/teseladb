//! An integer without a limit of digits, as the oracle of the tests of the 256-bit integer.
//!
//! It is written for clarity and not for speed: a sign and the limbs of the magnitude, with the schoolbook
//! algorithms. The 256-bit integer is fast and intricate; this is slow and plain, and the two must agree.

use std::cmp::Ordering;
use std::fmt;
use std::ops::{Add, BitAnd, BitOr, BitXor, Div, Mul, Neg, Rem, Shl, Shr, Sub};

/// The bits of a limb.
const LIMB_BITS: usize = 32;
/// The largest power of ten a limb holds, and its digits.
const DECIMAL_CHUNK: u32 = 1_000_000_000;
const DECIMAL_CHUNK_DIGITS: usize = 9;

/// A whole number of any size: its sign and its magnitude in limbs, the least significant first and none of
/// them a leading zero. Zero has no limbs and is not negative.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BigInt {
    negative: bool,
    limbs: Vec<u32>,
}

fn trimmed(mut limbs: Vec<u32>) -> Vec<u32> {
    while limbs.last() == Some(&0) {
        limbs.pop();
    }
    limbs
}

fn compare(a: &[u32], b: &[u32]) -> Ordering {
    a.len().cmp(&b.len()).then_with(|| a.iter().rev().cmp(b.iter().rev()))
}

fn sum(a: &[u32], b: &[u32]) -> Vec<u32> {
    let mut out = Vec::with_capacity(a.len().max(b.len()) + 1);
    let mut carry = 0_u64;
    for i in 0..a.len().max(b.len()) {
        let total = u64::from(*a.get(i).unwrap_or(&0)) + u64::from(*b.get(i).unwrap_or(&0)) + carry;
        out.push(total as u32);
        carry = total >> LIMB_BITS;
    }
    out.push(carry as u32);
    trimmed(out)
}

/// `a - b` for `a >= b`.
fn difference(a: &[u32], b: &[u32]) -> Vec<u32> {
    let mut out = Vec::with_capacity(a.len());
    let mut borrow = 0_i64;
    for (i, limb) in a.iter().enumerate() {
        let total = i64::from(*limb) - i64::from(*b.get(i).unwrap_or(&0)) - borrow;
        out.push(total.rem_euclid(1 << LIMB_BITS) as u32);
        borrow = i64::from(total < 0);
    }
    assert_eq!(borrow, 0, "the smaller magnitude was subtracted from");
    trimmed(out)
}

fn product(a: &[u32], b: &[u32]) -> Vec<u32> {
    let mut out = vec![0_u32; a.len() + b.len()];
    for (i, x) in a.iter().enumerate() {
        let mut carry = 0_u64;
        for (j, y) in b.iter().enumerate() {
            let total = u64::from(*x) * u64::from(*y) + u64::from(out[i + j]) + carry;
            out[i + j] = total as u32;
            carry = total >> LIMB_BITS;
        }
        out[i + b.len()] = carry as u32;
    }
    trimmed(out)
}

fn shifted_left(a: &[u32], bits: usize) -> Vec<u32> {
    let mut out = vec![0_u32; bits / LIMB_BITS];
    let within = bits % LIMB_BITS;
    let mut carry = 0_u64;
    for limb in a {
        let total = (u64::from(*limb) << within) | carry;
        out.push(total as u32);
        carry = total >> LIMB_BITS;
    }
    out.push(carry as u32);
    trimmed(out)
}

fn shifted_right(a: &[u32], bits: usize) -> Vec<u32> {
    let within = bits % LIMB_BITS;
    let kept = a.get(bits / LIMB_BITS..).unwrap_or(&[]);
    let out = (0..kept.len()).map(|i| {
        let above = u64::from(*kept.get(i + 1).unwrap_or(&0));
        (((above << LIMB_BITS) | u64::from(kept[i])) >> within) as u32
    });
    trimmed(out.collect())
}

fn bit(a: &[u32], index: usize) -> bool {
    a.get(index / LIMB_BITS).is_some_and(|limb| limb >> (index % LIMB_BITS) & 1 == 1)
}

/// The quotient and the remainder of two magnitudes, a bit of the dividend at a time.
fn quotient_and_remainder(a: &[u32], b: &[u32]) -> (Vec<u32>, Vec<u32>) {
    assert!(!b.is_empty(), "attempt to divide by zero");
    let mut quotient = vec![0_u32; a.len()];
    let mut remainder = Vec::new();
    for index in (0..a.len() * LIMB_BITS).rev() {
        remainder = shifted_left(&remainder, 1);
        if bit(a, index) {
            remainder = sum(&remainder, &[1]);
        }
        if compare(&remainder, b) != Ordering::Less {
            remainder = difference(&remainder, b);
            quotient[index / LIMB_BITS] |= 1 << (index % LIMB_BITS);
        }
    }
    (trimmed(quotient), remainder)
}

impl BigInt {
    fn new(negative: bool, limbs: Vec<u32>) -> Self {
        let limbs = trimmed(limbs);
        Self { negative: negative && !limbs.is_empty(), limbs }
    }

    pub(crate) fn from_u128(value: u128) -> Option<Self> {
        Some(Self::new(false, (0..4).map(|i| (value >> (i * LIMB_BITS)) as u32).collect()))
    }

    pub(crate) fn from_i128(value: i128) -> Option<Self> {
        Self::from_u128(value.unsigned_abs()).map(|magnitude| Self::new(value < 0, magnitude.limbs))
    }

    /// The integer whose two's complement these bytes are, the least significant first.
    pub(crate) fn from_signed_bytes_le(bytes: &[u8]) -> Self {
        let negative = bytes.last().is_some_and(|top| top & 0x80 != 0);
        let limbs: Vec<u32> = bytes
            .chunks(4)
            .map(|chunk| {
                let mut limb = if negative { [0xff; 4] } else { [0; 4] };
                limb[..chunk.len()].copy_from_slice(chunk);
                u32::from_le_bytes(limb)
            })
            .collect();
        Self::from_twos(&limbs)
    }

    /// The two's complement of the integer in the fewest bytes that hold it, the least significant first.
    pub(crate) fn to_signed_bytes_le(&self) -> Vec<u8> {
        let mut bytes: Vec<u8> =
            self.twos(self.limbs.len() + 1).iter().flat_map(|l| l.to_le_bytes()).collect();
        let fill = if self.negative { 0xff } else { 0 };
        while bytes.len() > 1
            && bytes[bytes.len() - 1] == fill
            && (bytes[bytes.len() - 2] & 0x80 != 0) == self.negative
        {
            bytes.pop();
        }
        bytes
    }

    pub(crate) fn to_i128(&self) -> Option<i128> {
        let bytes = self.to_signed_bytes_le();
        (bytes.len() <= 16).then(|| {
            let mut all = if self.negative { [0xff; 16] } else { [0; 16] };
            all[..bytes.len()].copy_from_slice(&bytes);
            i128::from_le_bytes(all)
        })
    }

    pub(crate) fn is_negative(&self) -> bool {
        self.negative
    }

    pub(crate) fn abs(&self) -> Self {
        Self::new(false, self.limbs.clone())
    }

    pub(crate) fn pow(&self, exponent: u32) -> Self {
        let mut result = Self::new(false, vec![1]);
        for index in (0..u32::BITS - exponent.leading_zeros()).rev() {
            result = result.clone() * result;
            if exponent >> index & 1 == 1 {
                result = result * self.clone();
            }
        }
        result
    }

    /// The two's complement of the integer in `width` limbs, which must be more than its magnitude takes.
    fn twos(&self, width: usize) -> Vec<u32> {
        assert!(width > self.limbs.len());
        let mut limbs = self.limbs.clone();
        limbs.resize(width, 0);
        if self.negative {
            let mut carry = true;
            for limb in &mut limbs {
                let (flipped, overflow) = (!*limb).overflowing_add(u32::from(carry));
                *limb = flipped;
                carry = overflow;
            }
        }
        limbs
    }

    fn from_twos(limbs: &[u32]) -> Self {
        if limbs.last().is_none_or(|top| top >> (LIMB_BITS - 1) == 0) {
            return Self::new(false, limbs.to_vec());
        }
        let mut carry = true;
        let magnitude = limbs.iter().map(|limb| {
            let (flipped, overflow) = (!*limb).overflowing_add(u32::from(carry));
            carry = overflow;
            flipped
        });
        Self::new(true, magnitude.collect())
    }

    fn bitwise(self, other: Self, operation: fn(u32, u32) -> u32) -> Self {
        let width = self.limbs.len().max(other.limbs.len()) + 1;
        let limbs: Vec<u32> =
            self.twos(width).iter().zip(other.twos(width)).map(|(a, b)| operation(*a, b)).collect();
        Self::from_twos(&limbs)
    }
}

impl Ord for BigInt {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self.negative, other.negative) {
            (false, true) => Ordering::Greater,
            (true, false) => Ordering::Less,
            (false, false) => compare(&self.limbs, &other.limbs),
            (true, true) => compare(&other.limbs, &self.limbs),
        }
    }
}

impl PartialOrd for BigInt {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Neg for BigInt {
    type Output = Self;

    fn neg(self) -> Self {
        Self::new(!self.negative, self.limbs)
    }
}

impl Add for BigInt {
    type Output = Self;

    fn add(self, other: Self) -> Self {
        if self.negative == other.negative {
            return Self::new(self.negative, sum(&self.limbs, &other.limbs));
        }
        match compare(&self.limbs, &other.limbs) {
            Ordering::Less => Self::new(other.negative, difference(&other.limbs, &self.limbs)),
            _ => Self::new(self.negative, difference(&self.limbs, &other.limbs)),
        }
    }
}

impl Sub for BigInt {
    type Output = Self;

    fn sub(self, other: Self) -> Self {
        self + -other
    }
}

impl Mul for BigInt {
    type Output = Self;

    fn mul(self, other: Self) -> Self {
        Self::new(self.negative != other.negative, product(&self.limbs, &other.limbs))
    }
}

/// The quotient towards zero.
impl Div for BigInt {
    type Output = Self;

    fn div(self, other: Self) -> Self {
        Self::new(
            self.negative != other.negative,
            quotient_and_remainder(&self.limbs, &other.limbs).0,
        )
    }
}

/// The remainder of the quotient towards zero: it has the sign of the dividend.
impl Rem for BigInt {
    type Output = Self;

    fn rem(self, other: Self) -> Self {
        Self::new(self.negative, quotient_and_remainder(&self.limbs, &other.limbs).1)
    }
}

impl BitAnd for BigInt {
    type Output = Self;

    fn bitand(self, other: Self) -> Self {
        self.bitwise(other, |a, b| a & b)
    }
}

impl BitOr for BigInt {
    type Output = Self;

    fn bitor(self, other: Self) -> Self {
        self.bitwise(other, |a, b| a | b)
    }
}

impl BitXor for BigInt {
    type Output = Self;

    fn bitxor(self, other: Self) -> Self {
        self.bitwise(other, |a, b| a ^ b)
    }
}

impl Shl<u8> for BigInt {
    type Output = Self;

    fn shl(self, bits: u8) -> Self {
        Self::new(self.negative, shifted_left(&self.limbs, usize::from(bits)))
    }
}

/// The shift that keeps the sign: the floor of the division by the power of two.
impl Shr<u8> for BigInt {
    type Output = Self;

    fn shr(self, bits: u8) -> Self {
        if !self.negative {
            return Self::new(false, shifted_right(&self.limbs, usize::from(bits)));
        }
        let below = shifted_right(&difference(&self.limbs, &[1]), usize::from(bits));
        Self::new(true, sum(&below, &[1]))
    }
}

impl From<i32> for BigInt {
    fn from(value: i32) -> Self {
        Self::new(value < 0, vec![value.unsigned_abs()])
    }
}

/// A whole number from its decimal digits, with a sign or without one.
impl std::str::FromStr for BigInt {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let (negative, digits) = match text.as_bytes().first() {
            Some(b'-') => (true, &text[1..]),
            Some(b'+') => (false, &text[1..]),
            _ => (false, text),
        };
        if digits.is_empty() || !digits.bytes().all(|digit| digit.is_ascii_digit()) {
            return Err(format!("{text:?} is not a whole number"));
        }
        let magnitude = digits.bytes().fold(Vec::new(), |limbs, digit| {
            sum(&product(&limbs, &[10]), &[u32::from(digit - b'0')])
        });
        Ok(Self::new(negative, magnitude))
    }
}

impl Div<&BigInt> for &BigInt {
    type Output = BigInt;

    fn div(self, other: &BigInt) -> BigInt {
        self.clone() / other.clone()
    }
}

impl Rem<&BigInt> for &BigInt {
    type Output = BigInt;

    fn rem(self, other: &BigInt) -> BigInt {
        self.clone() % other.clone()
    }
}

impl Mul<i32> for BigInt {
    type Output = Self;

    fn mul(self, other: i32) -> Self {
        self * Self::from(other)
    }
}

impl Add<i32> for BigInt {
    type Output = Self;

    fn add(self, other: i32) -> Self {
        self + Self::from(other)
    }
}

impl fmt::Display for BigInt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut chunks = Vec::new();
        let mut rest = self.limbs.clone();
        while !rest.is_empty() {
            let mut remainder = 0_u64;
            for limb in rest.iter_mut().rev() {
                let total = (remainder << LIMB_BITS) | u64::from(*limb);
                *limb = (total / u64::from(DECIMAL_CHUNK)) as u32;
                remainder = total % u64::from(DECIMAL_CHUNK);
            }
            chunks.push(remainder);
            rest = trimmed(rest);
        }
        let mut digits = chunks.pop().unwrap_or(0).to_string();
        for chunk in chunks.iter().rev() {
            digits.push_str(&format!("{chunk:0DECIMAL_CHUNK_DIGITS$}"));
        }
        f.pad_integral(!self.negative, "", &digits)
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::BigInt;

    const VALUES: [i128; 13] = [
        0,
        1,
        -1,
        2,
        -2,
        255,
        -256,
        1 << 32,
        -(1 << 32) - 1,
        987_654_321_987_654_321,
        -123_456_789_123_456_789_123,
        i64::MAX as i128,
        i64::MIN as i128,
    ];

    fn big(value: i128) -> BigInt {
        BigInt::from_i128(value).unwrap()
    }

    #[test]
    fn the_oracle_agrees_with_the_machine_where_the_machine_reaches() {
        for a in VALUES {
            assert_eq!(big(a).to_string(), a.to_string());
            assert_eq!(big(a).to_i128(), Some(a));
            assert_eq!(BigInt::from_signed_bytes_le(&a.to_le_bytes()), big(a));
            assert_eq!(
                (big(a).abs(), -big(a), big(a).is_negative()),
                (big(a.abs()), big(-a), a < 0)
            );
            for shift in [0_u8, 1, 31, 32, 33, 40] {
                assert_eq!(big(a) >> shift, big(a >> shift), "{a} >> {shift}");
                assert_eq!(big(a) << shift, big(a << shift), "{a} << {shift}");
            }
            for b in VALUES {
                assert_eq!(big(a).cmp(&big(b)), a.cmp(&b), "{a} cmp {b}");
                assert_eq!(big(a) + big(b), big(a + b), "{a} + {b}");
                assert_eq!(big(a) - big(b), big(a - b), "{a} - {b}");
                assert_eq!(big(a) & big(b), big(a & b), "{a} & {b}");
                assert_eq!(big(a) | big(b), big(a | b), "{a} | {b}");
                assert_eq!(big(a) ^ big(b), big(a ^ b), "{a} ^ {b}");
                if let Some(product) = a.checked_mul(b) {
                    assert_eq!(big(a) * big(b), big(product), "{a} * {b}");
                }
                if b != 0 {
                    assert_eq!(big(a) / big(b), big(a / b), "{a} / {b}");
                    assert_eq!(big(a) % big(b), big(a % b), "{a} % {b}");
                }
            }
        }
    }

    #[test]
    fn the_oracle_goes_past_the_machine() {
        let large = big(i128::MAX) * big(i128::MAX);
        assert_eq!(large.to_i128(), None);
        assert_eq!(
            large.to_string(),
            "28948022309329048855892746252171976962977213799489202546401021394546514198529"
        );
        assert_eq!(large.clone() / big(i128::MAX), big(i128::MAX));
        assert_eq!(big(-3).pow(5), big(-243));
        assert_eq!(big(2).pow(200), big(1) << 200);
        assert_eq!(big(10).pow(0), big(1));
        assert_eq!(format!("{:>6}|{:<5}|", big(-42), big(7)), "   -42|7    |");
        assert!(big(-1) < big(0) && big(i128::MIN) < big(-1) && large > big(i128::MAX));
    }

    #[test]
    fn the_bytes_of_the_oracle_are_the_fewest_that_keep_the_sign() {
        for (value, bytes) in [
            (0, vec![0]),
            (127, vec![127]),
            (128, vec![128, 0]),
            (-128, vec![128]),
            (-129, vec![127, 255]),
            (-1, vec![255]),
            (256, vec![0, 1]),
            (-32768, vec![0, 128]),
            (1 << 32, vec![0, 0, 0, 0, 1]),
        ] {
            assert_eq!(big(value).to_signed_bytes_le(), bytes, "{value}");
            assert_eq!(BigInt::from_signed_bytes_le(&bytes), big(value), "{value}");
        }
        assert_eq!(BigInt::from_u128(u128::MAX).unwrap().to_signed_bytes_le().len(), 17);
        assert_eq!(BigInt::from_signed_bytes_le(&[]), big(0));
    }

    #[test]
    #[should_panic(expected = "attempt to divide by zero")]
    fn the_oracle_does_not_divide_by_zero() {
        let _ = big(1) / big(0);
    }
    #[test]
    fn a_number_is_read_from_its_digits_with_its_sign() {
        let read = |text: &str| text.parse::<BigInt>();
        assert_eq!(read("0").map(|value| value.to_string()), Ok("0".to_string()));
        assert_eq!(read("-0"), read("+000"));
        let long = "-123456789012345678901234567890123456789012345678901234567890";
        assert_eq!(read(long).map(|value| value.to_string()), Ok(long.to_string()));
        assert_eq!(read("+42"), Ok(BigInt::from(42)));
        assert!(
            read("").is_err() && read("-").is_err() && read("1 2").is_err() && read("1e3").is_err()
        );
    }

    #[test]
    fn a_number_is_divided_by_reference_and_changed_by_a_small_one() {
        let (seven, two) = (BigInt::from(-7), BigInt::from(2));
        assert_eq!(&seven / &two, BigInt::from(-3));
        assert_eq!(&seven % &two, BigInt::from(-1));
        assert_eq!(seven.clone() * 3, BigInt::from(-21));
        assert_eq!(seven + 10, BigInt::from(3));
        assert_eq!(BigInt::from(i32::MIN).to_string(), "-2147483648");
    }
}
