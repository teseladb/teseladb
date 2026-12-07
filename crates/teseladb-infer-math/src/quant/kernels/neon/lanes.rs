//! The NEON instructions of the quantization kernels that Miri does not interpret, lane by lane with the
//! instructions' rules: `core::arch` sends them to LLVM's own operations of aarch64 (`fmaxnm`, `fminnm`, `fcvtns`,
//! `sqxtn`, `sqxtun`, `srshl`), which the interpreter lacks. Under Miri the kernels of [`super`] call these in their
//! place; natively the tests below hold each one to its instruction, bit for bit.

use std::arch::aarch64::{
    float32x4_t, int8x8_t, int16x4_t, int16x8_t, int32x4_t, uint8x8_t, vld1_s8, vld1_s16, vld1_u8,
    vld1q_f32, vld1q_s32, vst1q_f32, vst1q_s16, vst1q_s32,
};

/// The quiet bit of a single-precision NaN.
const QUIET: u32 = 0x0040_0000;

fn is_signalling(x: f32) -> bool {
    x.is_nan() && x.to_bits() & QUIET == 0
}

fn quieted(x: f32) -> f32 {
    f32::from_bits(x.to_bits() | QUIET)
}

/// `FPMaxNum` and `FPMinNum` of one lane. A signalling NaN gives itself quieted (the first operand's first); two quiet
/// NaNs give the first; one quiet NaN gives the other operand. Of two equal values the bits are joined: AND for the
/// maximum (+0 of the two zeros), OR for the minimum (-0).
fn num(a: f32, b: f32, max: bool) -> f32 {
    if is_signalling(a) {
        return quieted(a);
    }
    if is_signalling(b) {
        return quieted(b);
    }
    match (a.is_nan(), b.is_nan()) {
        (true, true) => return a,
        (true, false) => return b,
        (false, true) => return a,
        (false, false) => {}
    }
    if a == b {
        let bits = if max { a.to_bits() & b.to_bits() } else { a.to_bits() | b.to_bits() };
        f32::from_bits(bits)
    } else if (a > b) == max {
        a
    } else {
        b
    }
}

#[target_feature(enable = "neon")]
fn f32s(v: float32x4_t) -> [f32; 4] {
    let mut a = [0.0_f32; 4];
    // SAFETY: `a` holds the four values the store writes.
    unsafe { vst1q_f32(a.as_mut_ptr(), v) };
    a
}

#[target_feature(enable = "neon")]
fn i32s(v: int32x4_t) -> [i32; 4] {
    let mut a = [0_i32; 4];
    // SAFETY: `a` holds the four values the store writes.
    unsafe { vst1q_s32(a.as_mut_ptr(), v) };
    a
}

#[target_feature(enable = "neon")]
fn i16s(v: int16x8_t) -> [i16; 8] {
    let mut a = [0_i16; 8];
    // SAFETY: `a` holds the eight values the store writes.
    unsafe { vst1q_s16(a.as_mut_ptr(), v) };
    a
}

#[target_feature(enable = "neon")]
fn from_f32s(a: [f32; 4]) -> float32x4_t {
    // SAFETY: `a` holds the four values the load reads.
    unsafe { vld1q_f32(a.as_ptr()) }
}

#[target_feature(enable = "neon")]
fn from_i32s(a: [i32; 4]) -> int32x4_t {
    // SAFETY: `a` holds the four values the load reads.
    unsafe { vld1q_s32(a.as_ptr()) }
}

/// `vmaxnmq_f32` (`fmaxnm`).
#[target_feature(enable = "neon")]
pub(super) fn vmaxnmq_f32(a: float32x4_t, b: float32x4_t) -> float32x4_t {
    let (a, b) = (f32s(a), f32s(b));
    from_f32s(std::array::from_fn(|i| num(a[i], b[i], true)))
}

/// `vminnmq_f32` (`fminnm`).
#[target_feature(enable = "neon")]
pub(super) fn vminnmq_f32(a: float32x4_t, b: float32x4_t) -> float32x4_t {
    let (a, b) = (f32s(a), f32s(b));
    from_f32s(std::array::from_fn(|i| num(a[i], b[i], false)))
}

/// `vcvtnq_s32_f32` (`fcvtns`): to the nearest, ties to even, saturated; NaN gives 0, as `as` does.
#[target_feature(enable = "neon")]
pub(super) fn vcvtnq_s32_f32(a: float32x4_t) -> int32x4_t {
    let a = f32s(a);
    from_i32s(std::array::from_fn(|i| a[i].round_ties_even() as i32))
}

/// `vqmovn_s16` (`sqxtn`): each lane saturated to `i8`.
#[target_feature(enable = "neon")]
pub(super) fn vqmovn_s16(a: int16x8_t) -> int8x8_t {
    let a = i16s(a);
    let n: [i8; 8] =
        std::array::from_fn(|i| a[i].clamp(i16::from(i8::MIN), i16::from(i8::MAX)) as i8);
    // SAFETY: `n` holds the eight values the load reads.
    unsafe { vld1_s8(n.as_ptr()) }
}

/// `vqmovun_s16` (`sqxtun`): each lane saturated to `u8`.
#[target_feature(enable = "neon")]
pub(super) fn vqmovun_s16(a: int16x8_t) -> uint8x8_t {
    let a = i16s(a);
    let n: [u8; 8] = std::array::from_fn(|i| a[i].clamp(0, i16::from(u8::MAX)) as u8);
    // SAFETY: `n` holds the eight values the load reads.
    unsafe { vld1_u8(n.as_ptr()) }
}

/// `vqmovn_s32` (`sqxtn`): each lane saturated to `i16`.
#[target_feature(enable = "neon")]
pub(super) fn vqmovn_s32(a: int32x4_t) -> int16x4_t {
    let a = i32s(a);
    let n: [i16; 4] =
        std::array::from_fn(|i| a[i].clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16);
    // SAFETY: `n` holds the four values the load reads.
    unsafe { vld1_s16(n.as_ptr()) }
}

/// One lane of `srshl`: the shift is the signed low byte of `s`; left when positive (the bits above 32 dropped),
/// right with rounding when negative, the half added before the shift in 64 bits.
fn rounding_shift(x: i32, s: i32) -> i32 {
    let shift = i32::from(s as i8);
    if shift >= 0 {
        return if shift >= 32 { 0 } else { x.wrapping_shl(shift as u32) };
    }
    let n = -shift;
    // From 33 places on, `x + 2^(n-1)` lies in `[0, 2^n)` for every `x` of 32 bits.
    if n >= 33 {
        return 0;
    }
    ((i64::from(x) + (1_i64 << (n - 1))) >> n) as i32
}

/// `vrshlq_s32` (`srshl`).
#[target_feature(enable = "neon")]
pub(super) fn vrshlq_s32(a: int32x4_t, b: int32x4_t) -> int32x4_t {
    let (a, b) = (i32s(a), i32s(b));
    from_i32s(std::array::from_fn(|i| rounding_shift(a[i], b[i])))
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use std::arch::aarch64 as native;
    use std::arch::aarch64::{int8x8_t, int16x4_t, uint8x8_t, vst1_s8, vst1_s16, vst1_u8};

    use super::{f32s, from_f32s, from_i32s, i32s};

    const QNAN: f32 = f32::NAN;
    /// A signalling NaN with a payload.
    const SNAN: f32 = f32::from_bits(0x7f80_0001);
    const NEG_QNAN: f32 = f32::from_bits(0xffc0_0005);

    /// NaNs, the zeros, the infinities, the bounds of 8 and 16 bits and the values beside them, halves, the ends
    /// of `i32` and the smallest values.
    const FLOATS: [f32; 24] = [
        QNAN,
        NEG_QNAN,
        SNAN,
        0.0,
        -0.0,
        f32::INFINITY,
        f32::NEG_INFINITY,
        -128.0,
        127.0,
        -128.5,
        127.5,
        255.5,
        -0.5,
        0.5,
        1.5,
        2.5,
        32767.5,
        -32768.5,
        2_147_483_648.0,
        -2_147_483_904.0,
        f32::MAX,
        f32::MIN_POSITIVE,
        f32::from_bits(1),
        -f32::from_bits(1),
    ];

    fn bits(v: [f32; 4]) -> [u32; 4] {
        v.map(f32::to_bits)
    }

    fn pairs() -> impl Iterator<Item = ([f32; 4], [f32; 4])> {
        FLOATS.chunks(4).flat_map(|a| {
            FLOATS.chunks(4).map(move |b| (a.try_into().expect("4"), b.try_into().expect("4")))
        })
    }

    #[test]
    fn maxnm_and_minnm_give_the_number_beside_a_quiet_nan_and_the_signed_zero_of_their_side() {
        // SAFETY: NEON is part of every aarch64 CPU.
        unsafe {
            let max = f32s(super::vmaxnmq_f32(
                from_f32s([QNAN, 0.0, -0.0, -200.0]),
                from_f32s([3.0, -0.0, 0.0, -128.0]),
            ));
            assert_eq!(bits(max), bits([3.0, 0.0, 0.0, -128.0]));
            let min = f32s(super::vminnmq_f32(
                from_f32s([3.0, 0.0, -0.0, 300.0]),
                from_f32s([QNAN, -0.0, 0.0, 127.0]),
            ));
            assert_eq!(bits(min), bits([3.0, -0.0, -0.0, 127.0]));
        }
    }

    #[test]
    fn the_lanes_match_the_instructions_on_nans_zeros_and_bounds() {
        if cfg!(miri) {
            return;
        }
        // SAFETY: NEON is part of every aarch64 CPU.
        unsafe {
            for (a, b) in pairs() {
                let (va, vb) = (from_f32s(a), from_f32s(b));
                let ours = bits(f32s(super::vmaxnmq_f32(va, vb)));
                assert_eq!(ours, bits(f32s(native::vmaxnmq_f32(va, vb))), "max {a:?} {b:?}");
                let ours = bits(f32s(super::vminnmq_f32(va, vb)));
                assert_eq!(ours, bits(f32s(native::vminnmq_f32(va, vb))), "min {a:?} {b:?}");
            }
            for a in FLOATS.chunks(4) {
                let v = from_f32s(a.try_into().expect("4"));
                let ours = i32s(super::vcvtnq_s32_f32(v));
                assert_eq!(ours, i32s(native::vcvtnq_s32_f32(v)), "cvtn {a:?}");
            }
        }
    }

    #[test]
    fn the_narrowings_and_the_rounding_shift_match_the_instructions() {
        if cfg!(miri) {
            return;
        }
        let ints: [i32; 16] = [
            i32::MIN,
            i32::MIN + 1,
            -65_536,
            -32_769,
            -32_768,
            -129,
            -128,
            -1,
            0,
            1,
            127,
            128,
            255,
            256,
            32_767,
            i32::MAX,
        ];
        let shifts: [i32; 16] =
            [-128, -64, -33, -32, -31, -17, -2, -1, 0, 1, 2, 31, 32, 33, 127, 0x1ff];
        // SAFETY: NEON is part of every aarch64 CPU.
        unsafe {
            for a in ints.chunks(4) {
                let va = from_i32s(a.try_into().expect("4"));
                assert_eq!(s16x4(super::vqmovn_s32(va)), s16x4(native::vqmovn_s32(va)), "{a:?}");
                for s in shifts.chunks(4) {
                    let vs = from_i32s(s.try_into().expect("4"));
                    let ours = i32s(super::vrshlq_s32(va, vs));
                    assert_eq!(ours, i32s(native::vrshlq_s32(va, vs)), "{a:?} by {s:?}");
                }
            }
            for a in ints.chunks(8) {
                let h: [i16; 8] =
                    a.iter().map(|&x| x.clamp(-32_768, 32_767) as i16).collect::<Vec<_>>()[..]
                        .try_into()
                        .expect("8");
                let v = native::vld1q_s16(h.as_ptr());
                assert_eq!(s8x8(super::vqmovn_s16(v)), s8x8(native::vqmovn_s16(v)), "{h:?}");
                assert_eq!(u8x8(super::vqmovun_s16(v)), u8x8(native::vqmovun_s16(v)), "{h:?}");
            }
        }
    }

    fn s16x4(v: int16x4_t) -> [i16; 4] {
        let mut a = [0_i16; 4];
        // SAFETY: `a` holds the four values the store writes; NEON is part of every aarch64 CPU.
        unsafe { vst1_s16(a.as_mut_ptr(), v) };
        a
    }

    fn s8x8(v: int8x8_t) -> [i8; 8] {
        let mut a = [0_i8; 8];
        // SAFETY: `a` holds the eight values the store writes; NEON is part of every aarch64 CPU.
        unsafe { vst1_s8(a.as_mut_ptr(), v) };
        a
    }

    fn u8x8(v: uint8x8_t) -> [u8; 8] {
        let mut a = [0_u8; 8];
        // SAFETY: `a` holds the eight values the store writes; NEON is part of every aarch64 CPU.
        unsafe { vst1_u8(a.as_mut_ptr(), v) };
        a
    }
}
