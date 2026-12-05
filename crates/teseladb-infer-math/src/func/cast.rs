// Origin: 89fa727f7d2a1e8b87583cccc0044d5fbe981ed1546729249e5a9d708b991c6b
// Origin: d9286901c31da94d100fece9be00fb4a7caaced1ce2a144a3e46dd0e306fe52b
//! Conversions between 16-bit floats and `f32` (`cast.cpp`): the importer turns the 16-bit tensors of a model into
//! `f32` with them. The original's element loop converts each value exactly one way and rounds to the nearest even the
//! other; its NEON and F16C kernels give the same bits through the conversion instructions, whose Rust intrinsics take
//! the 16-bit float type that stable Rust does not have yet, so every CPU runs the element loop here.

/// A 16-bit float to `f32`, exactly.
pub(super) fn half_to_float(h: u16) -> f32 {
    let sign = u32::from(h & 0x8000) << 16;
    let exponent = u32::from(h >> 10) & 0x1f;
    let mantissa = u32::from(h & 0x03ff);
    let bits = match (exponent, mantissa) {
        (0, 0) => sign,
        (0, m) => {
            // A subnormal: normalize the mantissa into an `f32` exponent.
            let shift = m.leading_zeros() - 21;
            let m = (m << shift) & 0x03ff;
            sign | ((113 - shift) << 23) | (m << 13)
        }
        (0x1f, m) => sign | 0x7f80_0000 | (m << 13),
        (e, m) => sign | ((e + 112) << 23) | (m << 13),
    };
    f32::from_bits(bits)
}

/// An `f32` to a 16-bit float, rounded to the nearest even; NaN stays a quiet NaN and overflow becomes infinity.
pub(super) fn float_to_half(f: f32) -> u16 {
    let bits = f.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exponent = ((bits >> 23) & 0xff) as i32;
    let mantissa = bits & 0x007f_ffff;
    if exponent == 0xff {
        let payload = if mantissa == 0 { 0 } else { 0x0200 | (mantissa >> 13) as u16 };
        return sign | 0x7c00 | payload;
    }
    let e = exponent - 127 + 15;
    if e >= 0x1f {
        return sign | 0x7c00;
    }
    if e <= 0 {
        if e < -10 {
            return sign;
        }
        // A subnormal half: shift the full mantissa and round to the nearest even.
        let m = mantissa | 0x0080_0000;
        let shift = (14 - e) as u32;
        let half = m >> shift;
        let rest = m & ((1 << shift) - 1);
        let midpoint = 1 << (shift - 1);
        let round = u32::from(rest > midpoint || (rest == midpoint && half & 1 == 1));
        return sign | (half + round) as u16;
    }
    let half = ((e as u32) << 10) | (mantissa >> 13);
    let rest = mantissa & 0x1fff;
    let round = u32::from(rest > 0x1000 || (rest == 0x1000 && half & 1 == 1));
    // A carry out of the mantissa raises the exponent, up to infinity, as it should.
    sign | (half + round) as u16
}
