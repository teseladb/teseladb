//! A float read from its decimal text, by the method of Eisel and Lemire (Lemire, "Number Parsing at a Gigabyte
//! per Second", 2021).
//!
//! The text is scanned once into its digits as a whole number and a power of ten. When both are small the float is
//! one exact product or quotient. Otherwise the digits are multiplied by that power of five, kept to 128 bits in a
//! table, and the top of the product is the mantissa once rounded. The few texts this cannot settle, as one with
//! more digits than 64 bits hold that lands between two floats, are left to the caller.

use super::tables::{FIRST, FIVES};

/// A decimal number as it was written: `digits * 10^exponent`, with its sign.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Written {
    pub(super) negative: bool,
    pub(super) digits: u64,
    pub(super) exponent: i64,
    /// Whether the text had more digits than `digits` holds: the rest are in neither field.
    pub(super) cut: bool,
}

/// The most digits that always fit 64 bits.
const WHOLE_DIGITS: usize = 19;

/// The number that the eight bytes from `at` are, when all of them are digits.
#[inline]
fn eight_digits(text: &[u8], at: usize) -> Option<u64> {
    let bytes: [u8; 8] = text.get(at..at + 8)?.try_into().ok()?;
    let word = u64::from_le_bytes(bytes);
    // A digit is 0x30 to 0x39: its high half is three, and stays three when six is added to it.
    let halves = (word & 0xf0f0_f0f0_f0f0_f0f0)
        | ((word.wrapping_add(0x0606_0606_0606_0606) & 0xf0f0_f0f0_f0f0_f0f0) >> 4);
    if halves != 0x3333_3333_3333_3333 {
        return None;
    }
    // The eight digits are joined in three steps: into pairs, into fours and into the whole number.
    let word = word - 0x3030_3030_3030_3030;
    let pairs = word.wrapping_mul(10).wrapping_add(word >> 8);
    let low = (pairs & 0x0000_00ff_0000_00ff).wrapping_mul(100 + (1_000_000 << 32));
    let high = ((pairs >> 16) & 0x0000_00ff_0000_00ff).wrapping_mul(1 + (10_000 << 32));
    Some(low.wrapping_add(high) >> 32)
}

/// The number a text is, when the whole of it is a sign, digits with or without a point and an exponent. A name
/// as `inf`, and anything that is not a number, give `None`.
pub(super) fn scan(text: &[u8]) -> Option<Written> {
    let mut at = 0;
    let negative = match text.first() {
        Some(b'-') => {
            at = 1;
            true
        }
        Some(b'+') => {
            at = 1;
            false
        }
        _ => false,
    };
    let mut digits = 0_u64;
    // The digits kept, without the zeros before the first one that is not zero.
    let mut kept = 0;
    let mut cut = false;
    // How many places the point moves for the digits kept to be a whole number.
    let mut exponent = 0_i64;
    let whole_from = at;
    while kept + 8 <= WHOLE_DIGITS {
        let Some(eight) = eight_digits(text, at) else { break };
        // The zeros before the first digit that is not zero take no room.
        kept += if digits == 0 {
            eight.checked_ilog10().map_or(0, |tens| tens as usize + 1)
        } else {
            8
        };
        digits = digits * 100_000_000 + eight;
        at += 8;
    }
    while let Some(digit) = text.get(at).filter(|byte| byte.is_ascii_digit()) {
        if kept < WHOLE_DIGITS {
            digits = digits * 10 + u64::from(digit - b'0');
            kept += usize::from(digits != 0);
        } else {
            cut |= *digit != b'0';
            exponent += 1;
        }
        at += 1;
    }
    let mut any = at > whole_from;
    if text.get(at) == Some(&b'.') {
        at += 1;
        let fraction_from = at;
        while kept + 8 <= WHOLE_DIGITS {
            let Some(eight) = eight_digits(text, at) else { break };
            kept += if digits == 0 {
                eight.checked_ilog10().map_or(0, |tens| tens as usize + 1)
            } else {
                8
            };
            digits = digits * 100_000_000 + eight;
            exponent -= 8;
            at += 8;
        }
        while let Some(digit) = text.get(at).filter(|byte| byte.is_ascii_digit()) {
            if kept < WHOLE_DIGITS {
                digits = digits * 10 + u64::from(digit - b'0');
                kept += usize::from(digits != 0);
                exponent -= 1;
            } else {
                cut |= *digit != b'0';
            }
            at += 1;
        }
        any |= at > fraction_from;
    }
    if !any {
        return None;
    }
    if matches!(text.get(at), Some(b'e' | b'E')) {
        at += 1;
        let minus = match text.get(at) {
            Some(b'-') => {
                at += 1;
                true
            }
            Some(b'+') => {
                at += 1;
                false
            }
            _ => false,
        };
        let from = at;
        let mut written = 0_i64;
        while let Some(digit) = text.get(at).filter(|byte| byte.is_ascii_digit()) {
            // Past this no float is anything but zero or infinite, and the sum still fits.
            if written < 100_000 {
                written = written * 10 + i64::from(digit - b'0');
            }
            at += 1;
        }
        if at == from {
            return None;
        }
        exponent += if minus { -written } else { written };
    }
    (at == text.len()).then_some(Written { negative, digits, exponent, cut })
}

/// What a kind of float needs to be put together from decimal digits.
pub trait Binary: Copy {
    /// The bits of the mantissa that are stored.
    const MANTISSA_BITS: u32;
    /// The exponent of the smallest normal float, less the mantissa's place.
    const MINIMUM_EXPONENT: i32;
    /// The field of the exponent of an infinite.
    const INFINITE: i32;
    /// The powers of ten between which a product may land exactly between two floats.
    const TIE_POWERS: std::ops::RangeInclusive<i64>;
    /// The powers of ten outside which every number is zero or infinite.
    const POWERS: std::ops::RangeInclusive<i64>;
    /// The largest power of ten, and the largest whole number, that the float holds exactly.
    const EXACT_POWER: i64;
    const EXACT_DIGITS: u64;

    fn from_parts(mantissa: u64, exponent: i32, negative: bool) -> Self;
    fn exact(digits: u64, exponent: i64, negative: bool) -> Self;
}

/// The powers of ten a double holds exactly.
const TENS: [f64; 23] = [
    1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15, 1e16,
    1e17, 1e18, 1e19, 1e20, 1e21, 1e22,
];

/// The powers of ten a float of 32 bits holds exactly.
const SINGLE_TENS: [f32; 11] = [1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10];

impl Binary for f64 {
    const MANTISSA_BITS: u32 = 52;
    const MINIMUM_EXPONENT: i32 = -1023;
    const INFINITE: i32 = 0x7ff;
    const TIE_POWERS: std::ops::RangeInclusive<i64> = -4..=23;
    const POWERS: std::ops::RangeInclusive<i64> = -342..=308;
    const EXACT_POWER: i64 = 22;
    const EXACT_DIGITS: u64 = 1 << 53;

    #[inline]
    fn from_parts(mantissa: u64, exponent: i32, negative: bool) -> Self {
        f64::from_bits(mantissa | ((exponent as u64) << 52) | (u64::from(negative) << 63))
    }

    #[inline]
    fn exact(digits: u64, exponent: i64, negative: bool) -> Self {
        let value = digits as f64;
        let value = if exponent < 0 {
            value / TENS[(-exponent) as usize]
        } else {
            value * TENS[exponent as usize]
        };
        if negative { -value } else { value }
    }
}

impl Binary for f32 {
    const MANTISSA_BITS: u32 = 23;
    const MINIMUM_EXPONENT: i32 = -127;
    const INFINITE: i32 = 0xff;
    const TIE_POWERS: std::ops::RangeInclusive<i64> = -17..=10;
    const POWERS: std::ops::RangeInclusive<i64> = -64..=38;
    const EXACT_POWER: i64 = 10;
    const EXACT_DIGITS: u64 = 1 << 24;

    #[inline]
    fn from_parts(mantissa: u64, exponent: i32, negative: bool) -> Self {
        f32::from_bits(mantissa as u32 | ((exponent as u32) << 23) | (u32::from(negative) << 31))
    }

    #[inline]
    fn exact(digits: u64, exponent: i64, negative: bool) -> Self {
        let value = digits as f32;
        let value = if exponent < 0 {
            value / SINGLE_TENS[(-exponent) as usize]
        } else {
            value * SINGLE_TENS[exponent as usize]
        };
        if negative { -value } else { value }
    }
}

/// The mantissa and the field of the exponent of the float nearest to `digits * 10^power`, or `None` when the
/// product does not tell on which side of a tie it falls.
#[inline]
fn nearest<T: Binary>(digits: u64, power: i64) -> Option<(u64, i32)> {
    if digits == 0 || power < *T::POWERS.start() {
        return Some((0, 0));
    }
    if power > *T::POWERS.end() {
        return Some((0, T::INFINITE));
    }
    let zeros = digits.leading_zeros();
    let digits = digits << zeros;
    let (five_high, five_low) = FIVES[(power - FIRST) as usize];
    let mut product = u128::from(digits) * u128::from(five_high);
    // The bits the mantissa takes, with the hidden one, one to round and one that the product may lack.
    let precision = u64::MAX >> (T::MANTISSA_BITS + 3);
    if (product >> 64) as u64 & precision == precision {
        // The low half of the power could carry into the bits that are kept: it is multiplied too.
        let second = u128::from(digits) * u128::from(five_low);
        product = product.checked_add(second >> 64)?;
        if (product >> 64) as u64 & precision == precision && (product as u64).wrapping_add(1) == 0
        {
            // Still at the edge with every bit set: what was left out of the power decides, and it is not here.
            return None;
        }
    }
    let (high, low) = ((product >> 64) as u64, product as u64);
    let upper = (high >> 63) as i32;
    let shift = upper as u32 + 64 - T::MANTISSA_BITS - 3;
    let mut mantissa = high >> shift;
    // 217706 / 65536 is the logarithm in base two of ten.
    let mut exponent =
        ((217_706 * power) >> 16) as i32 + 63 + upper - zeros as i32 - T::MINIMUM_EXPONENT;
    if exponent <= 0 {
        // Under the smallest normal float: the mantissa loses the bits the exponent cannot take.
        if -exponent + 1 >= 64 {
            return Some((0, 0));
        }
        mantissa >>= -exponent + 1;
        mantissa += mantissa & 1;
        mantissa >>= 1;
        return Some((mantissa, i32::from(mantissa >= 1 << T::MANTISSA_BITS)));
    }
    if low <= 1 && T::TIE_POWERS.contains(&power) && mantissa & 3 == 1 && mantissa << shift == high
    {
        // Exactly halfway between two floats: the even one.
        mantissa &= !1;
    }
    mantissa += mantissa & 1;
    mantissa >>= 1;
    if mantissa >= 2 << T::MANTISSA_BITS {
        mantissa = 1 << T::MANTISSA_BITS;
        exponent += 1;
    }
    mantissa &= !(1 << T::MANTISSA_BITS);
    if exponent >= T::INFINITE {
        return Some((0, T::INFINITE));
    }
    Some((mantissa, exponent))
}

/// The float nearest to a written number, or `None` when this method does not settle it.
#[inline]
pub(super) fn float<T: Binary>(written: Written) -> Option<T> {
    let Written { negative, digits, exponent, cut } = written;
    if !cut && digits <= T::EXACT_DIGITS && (-T::EXACT_POWER..=T::EXACT_POWER).contains(&exponent) {
        // Both the digits and the power of ten are exact floats, and one operation rounds once.
        return Some(T::exact(digits, exponent, negative));
    }
    let (mantissa, field) = nearest::<T>(digits, exponent)?;
    if cut && nearest::<T>(digits + 1, exponent)? != (mantissa, field) {
        // The digits left out could tip the rounding.
        return None;
    }
    Some(T::from_parts(mantissa, field, negative))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::buffer::bigint::oracle::BigInt;

    fn number(value: u128) -> BigInt {
        BigInt::from_u128(value).expect("a number of 128 bits")
    }

    /// How many bits a positive number has.
    fn bits(value: &BigInt) -> u32 {
        let bytes = value.to_signed_bytes_le();
        let top = bytes.iter().rposition(|byte| *byte != 0).expect("a number that is not zero");
        top as u32 * 8 + (8 - bytes[top].leading_zeros())
    }

    /// `value` cut on the right to its 128 highest bits.
    fn top(value: BigInt) -> String {
        let length = bits(&value);
        (value / number(2).pow(length - 128)).to_string()
    }

    #[test]
    fn the_table_holds_each_power_of_five_to_128_bits() {
        // Interpreted, four of the rows: a division of the oracle takes seconds there.
        for q in (FIRST..=308).step_by(if cfg!(miri) { 200 } else { 1 }) {
            let (high, low) = FIVES[(q - FIRST) as usize];
            let row = number((u128::from(high) << 64) | u128::from(low)).to_string();
            let power = number(5).pow(q.unsigned_abs() as u32);

            let expected = if q >= 0 {
                let length = bits(&power);
                if length >= 128 {
                    top(power)
                } else {
                    (power * number(2).pow(128 - length)).to_string()
                }
            } else if q >= -27 {
                // The inverse to 128 bits, rounded up.
                let length = bits(&(power.clone() - number(1)));
                (number(2).pow(length + 127) / power + number(1)).to_string()
            } else {
                let length = bits(&(power.clone() - number(1)));
                top(number(2).pow(2 * length + 128) / power + number(1))
            };

            assert_eq!(row, expected, "5^{q}");
        }
    }

    #[test]
    fn eight_digits_are_read_at_once_and_anything_else_is_not() {
        assert_eq!(eight_digits(b"12345678", 0), Some(12_345_678));
        assert_eq!(eight_digits(b"x00000000", 1), Some(0));
        assert_eq!(eight_digits(b"99999999", 0), Some(99_999_999));
        for other in
            [&b"1234567"[..], b"1234567a", b"12345.78", b"/2345678", b"1234567:", b"-2345678"]
        {
            assert_eq!(eight_digits(other, 0), None);
        }
    }

    #[test]
    fn a_number_is_scanned_into_its_digits_and_its_power_of_ten() {
        let written =
            |negative, digits, exponent, cut| Some(Written { negative, digits, exponent, cut });
        assert_eq!(scan(b"12.5"), written(false, 125, -1, false));
        assert_eq!(scan(b"-1e3"), written(true, 1, 3, false));
        assert_eq!(scan(b"+.5E-2"), written(false, 5, -3, false));
        assert_eq!(scan(b"7."), written(false, 7, 0, false));
        assert_eq!(
            scan(b"000123456789012345678"),
            written(false, 123_456_789_012_345_678, 0, false)
        );
        assert_eq!(
            scan(b"12345678901234567890"),
            written(false, 1_234_567_890_123_456_789, 1, false)
        );
        assert_eq!(
            scan(b"1234567890123456789.01"),
            written(false, 1_234_567_890_123_456_789, 0, true)
        );
        for other in [
            &b""[..],
            b".",
            b"-",
            b"e5",
            b"1e",
            b"1e+",
            b"1 ",
            b" 1",
            b"inf",
            b"nan",
            b"1.2.3",
            b"0x1",
        ] {
            assert_eq!(scan(other), None, "{}", String::from_utf8_lossy(other));
        }
    }
}
