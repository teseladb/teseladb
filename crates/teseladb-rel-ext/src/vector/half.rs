//! Numbers of sixteen bits, which are kept as their bits and worked with as `f32`.

/// The bits of the infinity.
const INFINITY: u16 = 0x7c00;

/// The bits without the sign.
const MAGNITUDE: u16 = 0x7fff;

/// The number of some bits. There is no branch, so that a loop over many of them is done several at a time.
pub(super) fn to_f32(bits: u16) -> f32 {
    /// 2 ^ 112: the difference between the biases of the exponents.
    const REBIAS: f32 = f32::from_bits(0x7780_0000);
    let magnitude = u32::from(bits & MAGNITUDE);
    let finite = (f32::from_bits(magnitude << 13) * REBIAS).to_bits();
    let special = magnitude << 13 | 0x7f80_0000;
    let value = if magnitude >= u32::from(INFINITY) { special } else { finite };
    f32::from_bits(value | u32::from(bits & !MAGNITUDE) << 16)
}

/// The bits of the nearest number, the even one of two that are as near. One that is too big is infinite.
pub(super) fn from_f32(value: f32) -> u16 {
    /// 2 ^ 24: how many of the least number there are in one.
    const LEAST: f32 = 16_777_216.0;
    /// The bits of the first number that rounds to the infinity, and those of the least one that has all its digits.
    const TOO_BIG: u32 = 0x477f_f000;
    const NORMAL: u32 = 0x3880_0000;
    let bits = value.to_bits();
    let sign = (bits >> 16) as u16 & !MAGNITUDE;
    let magnitude = bits & 0x7fff_ffff;
    let rounded = if value.is_nan() {
        INFINITY | 0x200
    } else if magnitude >= TOO_BIG {
        INFINITY
    } else if magnitude >= NORMAL {
        let rebiased = magnitude - (112 << 23);
        ((rebiased + 0xfff + (rebiased >> 13 & 1)) >> 13) as u16
    } else {
        (f32::from_bits(magnitude) * LEAST).round_ties_even() as u16
    };
    sign | rounded
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_number_goes_and_comes_back() {
        for bits in 0..=u16::MAX {
            let value = to_f32(bits);
            if value.is_nan() {
                assert!(bits & MAGNITUDE > INFINITY && from_f32(value) & MAGNITUDE > INFINITY);
                continue;
            }
            assert_eq!(from_f32(value), bits, "{value}");
        }
        for (bits, value) in [(1, 5.960_464_5e-8), (0x3c00, 1.0), (0x7bff, 65504.0), (0xc100, -2.5)]
        {
            assert_eq!(to_f32(bits), value);
        }
        assert_eq!(to_f32(0xfc00), f32::NEG_INFINITY);
    }

    #[test]
    fn what_is_between_two_numbers_goes_to_the_nearest_and_a_tie_to_the_even_one() {
        for bits in 0..INFINITY - 1 {
            let [low, high] = [bits, bits + 1].map(to_f32);
            let half = f32::midpoint(low, high);
            let even = bits + (bits & 1);
            assert_eq!(from_f32(half), even);
            assert_eq!(from_f32(half.next_down()), bits);
            assert_eq!(from_f32(half.next_up()), bits + 1);
        }
        assert_eq!(from_f32(65520.0), INFINITY);
        assert_eq!(from_f32(65519.996), INFINITY - 1);
        assert_eq!(from_f32(-1e30), INFINITY | 0x8000);
        assert_eq!(from_f32(1e-8), 0);
    }
}
