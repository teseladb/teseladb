//! The fewest decimal digits that read back as a float, by the method of Ryu (Adams, PLDI 2018).
//!
//! A float `m * 2^e` stands for every real number nearer to it than to its neighbours. The method scales the float
//! and the two ends of that interval to decimal with one multiplication by a power of five from a table, and then
//! drops digits while the interval still holds a number that ends there. Of two candidates as near, the even one
//! stays.

use super::tables::{INVERSES, POWERS};

/// The bits the powers of the table have.
const POWER_BITS: i32 = 125;
/// The bits of the high half of a power, which is what a float of 32 bits needs of it.
const HALF_BITS: i32 = POWER_BITS - 64;

/// A float in decimal: `digits * 10^exponent`, with no zero at the end of the digits it could do without.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Decimal {
    pub(super) digits: u64,
    pub(super) exponent: i32,
}

/// The bits of `5^e`, for `e` up to 3528.
#[inline]
fn power_bits(e: i32) -> i32 {
    ((e as u32 * 1_217_359) >> 19) as i32 + 1
}

/// The whole part of `log10(2^e)`, for `e` up to 1650.
#[inline]
fn log10_of_two_to(e: i32) -> u32 {
    (e as u32 * 78_913) >> 18
}

/// The whole part of `log10(5^e)`, for `e` up to 2620.
#[inline]
fn log10_of_five_to(e: i32) -> u32 {
    (e as u32 * 732_923) >> 20
}

/// Whether `5^power` divides `value`.
#[inline]
fn divides_by_five_to(mut value: u64, power: u32) -> bool {
    let mut fives = 0;
    loop {
        let quotient = value / 5;
        if value != quotient * 5 {
            return fives >= power;
        }
        value = quotient;
        fives += 1;
    }
}

/// Whether `2^power` divides `value`.
#[inline]
fn divides_by_two_to(value: u64, power: u32) -> bool {
    value & ((1_u64 << power) - 1) == 0
}

/// `mantissa * power >> shift`, where the power has two halves of 64 bits and the shift is over 64.
#[inline]
fn scaled(mantissa: u64, power: (u64, u64), shift: u32) -> u64 {
    let low = u128::from(mantissa) * u128::from(power.0);
    let high = u128::from(mantissa) * u128::from(power.1);
    (((low >> 64) + high) >> (shift - 64)) as u64
}

/// `mantissa * power >> shift` for a mantissa of 32 bits and a power of 64, where the shift is over 32.
#[inline]
fn scaled_single(mantissa: u32, power: u64, shift: i32) -> u32 {
    let low = u64::from(mantissa) * (power & 0xffff_ffff);
    let high = u64::from(mantissa) * (power >> 32);
    (((low >> 32) + high) >> (shift - 32)) as u32
}

/// The shortest decimal of a double that is finite and not zero, from its bits without the sign.
pub(super) fn of_double(bits: u64) -> Decimal {
    let fraction = bits & ((1 << 52) - 1);
    let biased = ((bits >> 52) & 0x7ff) as i32;
    // The value is `mantissa * 2^exponent`; two more bits make room for the halves of the interval.
    let (exponent, mantissa) = if biased == 0 {
        (1 - 1023 - 52 - 2, fraction)
    } else {
        (biased - 1023 - 52 - 2, (1 << 52) | fraction)
    };

    // A whole number under 2^53 is its own shortest decimal, once the zeros at its end go to the exponent.
    if (-54..=-2).contains(&exponent) && mantissa & ((1 << (-exponent - 2)) - 1) == 0 {
        let mut digits = mantissa >> (-exponent - 2);
        let mut zeros = 0;
        while digits % 10 == 0 {
            digits /= 10;
            zeros += 1;
        }
        return Decimal { digits, exponent: zeros };
    }

    let even = mantissa & 1 == 0;
    let middle = 4 * mantissa;
    // The interval is half as wide below a power of two, where the floats are twice as dense.
    let narrow = u64::from(fraction != 0 || biased <= 1);

    let (mut value, mut above, mut below, decimal_exponent);
    let (mut below_ends_in_zeros, mut value_ends_in_zeros) = (false, false);
    if exponent >= 0 {
        let dropped = log10_of_two_to(exponent) - u32::from(exponent > 3);
        decimal_exponent = dropped as i32;
        let shift =
            (-exponent + dropped as i32 + POWER_BITS + power_bits(dropped as i32) - 1) as u32;
        let power = INVERSES[dropped as usize];
        value = scaled(middle, power, shift);
        above = scaled(middle + 2, power, shift);
        below = scaled(middle - 1 - narrow, power, shift);
        if dropped <= 21 {
            // Only then can a mantissa of 55 bits be a multiple of that power of five.
            if middle % 5 == 0 {
                value_ends_in_zeros = divides_by_five_to(middle, dropped);
            } else if even {
                below_ends_in_zeros = divides_by_five_to(middle - 1 - narrow, dropped);
            } else {
                above -= u64::from(divides_by_five_to(middle + 2, dropped));
            }
        }
    } else {
        let dropped = log10_of_five_to(-exponent) - u32::from(-exponent > 1);
        decimal_exponent = dropped as i32 + exponent;
        let five = -exponent - dropped as i32;
        let shift = (dropped as i32 - (power_bits(five) - POWER_BITS)) as u32;
        let power = POWERS[five as usize];
        value = scaled(middle, power, shift);
        above = scaled(middle + 2, power, shift);
        below = scaled(middle - 1 - narrow, power, shift);
        if dropped <= 1 {
            // The mantissa is a multiple of four: nothing but zeros was dropped.
            value_ends_in_zeros = true;
            if even {
                below_ends_in_zeros = narrow == 1;
            } else {
                above -= 1;
            }
        } else if dropped < 63 {
            value_ends_in_zeros = divides_by_two_to(middle, dropped);
        }
    }

    let mut removed = 0;
    let digits = if below_ends_in_zeros || value_ends_in_zeros {
        // The rare case: what was dropped may be exactly a half or exactly nothing.
        let mut last = 0;
        while above / 10 > below / 10 {
            below_ends_in_zeros &= below % 10 == 0;
            value_ends_in_zeros &= last == 0;
            last = value % 10;
            value /= 10;
            above /= 10;
            below /= 10;
            removed += 1;
        }
        if below_ends_in_zeros {
            while below % 10 == 0 {
                value_ends_in_zeros &= last == 0;
                last = value % 10;
                value /= 10;
                below /= 10;
                removed += 1;
            }
        }
        if value_ends_in_zeros && last == 5 && value % 2 == 0 {
            // Exactly a half: the even digit stays.
            last = 4;
        }
        value + u64::from((value == below && (!even || !below_ends_in_zeros)) || last >= 5)
    } else {
        let mut up = false;
        if above / 100 > below / 100 {
            up = value % 100 >= 50;
            value /= 100;
            above /= 100;
            below /= 100;
            removed += 2;
        }
        while above / 10 > below / 10 {
            up = value % 10 >= 5;
            value /= 10;
            above /= 10;
            below /= 10;
            removed += 1;
        }
        value + u64::from(value == below || up)
    };
    Decimal { digits, exponent: decimal_exponent + removed }
}

/// The shortest decimal of a float of 32 bits that is finite and not zero, from its bits without the sign.
pub(super) fn of_single(bits: u32) -> Decimal {
    let fraction = bits & ((1 << 23) - 1);
    let biased = ((bits >> 23) & 0xff) as i32;
    let (exponent, mantissa) = if biased == 0 {
        (1 - 127 - 23 - 2, fraction)
    } else {
        (biased - 127 - 23 - 2, (1 << 23) | fraction)
    };

    // A whole number under 2^24 is its own shortest decimal, once the zeros at its end go to the exponent.
    if (-25..=-2).contains(&exponent) && mantissa & ((1 << (-exponent - 2)) - 1) == 0 {
        let mut digits = mantissa >> (-exponent - 2);
        let mut zeros = 0;
        while digits % 10 == 0 {
            digits /= 10;
            zeros += 1;
        }
        return Decimal { digits: u64::from(digits), exponent: zeros };
    }

    let even = mantissa & 1 == 0;
    let middle = 4 * mantissa;
    let narrow = u32::from(fraction != 0 || biased <= 1);
    let (upper, lower) = (middle + 2, middle - 1 - narrow);

    let (mut value, mut above, mut below, decimal_exponent);
    let (mut below_ends_in_zeros, mut value_ends_in_zeros) = (false, false);
    let mut last = 0;
    if exponent >= 0 {
        let dropped = log10_of_two_to(exponent);
        decimal_exponent = dropped as i32;
        let shift = -exponent + dropped as i32 + HALF_BITS + power_bits(dropped as i32) - 1;
        let power = INVERSES[dropped as usize].1 + 1;
        value = scaled_single(middle, power, shift);
        above = scaled_single(upper, power, shift);
        below = scaled_single(lower, power, shift);
        if dropped != 0 && (above - 1) / 10 <= below / 10 {
            // No digit will be removed below: the one before the last is found with one power less.
            let less = dropped as i32 - 1;
            let shift = -exponent + less + HALF_BITS + power_bits(less) - 1;
            last = scaled_single(middle, INVERSES[less as usize].1 + 1, shift) % 10;
        }
        if dropped <= 9 {
            if middle % 5 == 0 {
                value_ends_in_zeros = divides_by_five_to(u64::from(middle), dropped);
            } else if even {
                below_ends_in_zeros = divides_by_five_to(u64::from(lower), dropped);
            } else {
                above -= u32::from(divides_by_five_to(u64::from(upper), dropped));
            }
        }
    } else {
        let dropped = log10_of_five_to(-exponent);
        decimal_exponent = dropped as i32 + exponent;
        let five = -exponent - dropped as i32;
        let shift = dropped as i32 - (power_bits(five) - HALF_BITS);
        let power = POWERS[five as usize].1;
        value = scaled_single(middle, power, shift);
        above = scaled_single(upper, power, shift);
        below = scaled_single(lower, power, shift);
        if dropped != 0 && (above - 1) / 10 <= below / 10 {
            let shift = dropped as i32 - 1 - (power_bits(five + 1) - HALF_BITS);
            last = scaled_single(middle, POWERS[five as usize + 1].1, shift) % 10;
        }
        if dropped <= 1 {
            value_ends_in_zeros = true;
            if even {
                below_ends_in_zeros = narrow == 1;
            } else {
                above -= 1;
            }
        } else if dropped < 31 {
            value_ends_in_zeros = divides_by_two_to(u64::from(middle), dropped - 1);
        }
    }

    let mut removed = 0;
    let digits = if below_ends_in_zeros || value_ends_in_zeros {
        while above / 10 > below / 10 {
            below_ends_in_zeros &= below % 10 == 0;
            value_ends_in_zeros &= last == 0;
            last = value % 10;
            value /= 10;
            above /= 10;
            below /= 10;
            removed += 1;
        }
        if below_ends_in_zeros {
            while below % 10 == 0 {
                value_ends_in_zeros &= last == 0;
                last = value % 10;
                value /= 10;
                below /= 10;
                removed += 1;
            }
        }
        if value_ends_in_zeros && last == 5 && value % 2 == 0 {
            last = 4;
        }
        value + u32::from((value == below && (!even || !below_ends_in_zeros)) || last >= 5)
    } else {
        while above / 10 > below / 10 {
            last = value % 10;
            value /= 10;
            above /= 10;
            below /= 10;
            removed += 1;
        }
        value + u32::from(value == below || last >= 5)
    };
    Decimal { digits: u64::from(digits), exponent: decimal_exponent + removed }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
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

    fn halves(row: (u64, u64)) -> String {
        number((u128::from(row.1) << 64) | u128::from(row.0)).to_string()
    }

    /// Every row of a table, or three of them when interpreted, where a division of the oracle takes seconds.
    fn rows(count: usize) -> impl Iterator<Item = usize> {
        (0..count).step_by(if cfg!(miri) { count / 3 } else { 1 })
    }

    #[test]
    fn the_table_of_powers_holds_each_power_of_five_to_125_bits() {
        for i in rows(POWERS.len()) {
            let power = number(5).pow(i as u32);
            let length = bits(&power);

            let expected = if length >= POWER_BITS as u32 {
                power / number(2).pow(length - POWER_BITS as u32)
            } else {
                power * number(2).pow(POWER_BITS as u32 - length)
            };

            assert_eq!(halves(POWERS[i]), expected.to_string(), "5^{i}");
        }
    }

    #[test]
    fn the_table_of_inverses_holds_each_inverse_rounded_up() {
        for i in rows(INVERSES.len()) {
            let power = number(5).pow(i as u32);
            let length = bits(&power);

            let expected = number(2).pow(length - 1 + POWER_BITS as u32) / power + number(1);

            assert_eq!(halves(INVERSES[i]), expected.to_string(), "5^{i}");
        }
    }

    #[test]
    fn the_logarithms_are_exact_over_the_exponents_a_double_has() {
        for e in 0..=1650_i32 {
            assert_eq!(log10_of_two_to(e), (f64::from(e) * 2_f64.log10()).floor() as u32, "2^{e}");
        }
        for e in 0..=2620_i32 {
            assert_eq!(log10_of_five_to(e), (f64::from(e) * 5_f64.log10()).floor() as u32, "5^{e}");
        }
        for e in 1..=340_i32 {
            assert_eq!(power_bits(e) as u32, bits(&number(5).pow(e as u32)), "5^{e}");
        }
    }
}
