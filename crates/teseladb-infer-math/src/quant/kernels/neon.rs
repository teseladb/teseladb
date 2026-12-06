// Origin: 421ad8f81f5da93c2988c9c14df9f0728e83a5b120b4e951c9899981ea980fa5
// Origin: 3a5771aa3d6782823c34e436692a0ebd35d2e53977f0ae43a1d88688ca6691f4
// Origin: d258da00a56d6d1d9b304b0acd5db4d0707b9547968bd0c4cfcc690d2bdf737e
// Origin: 5647f3e3e151d9904e95b9843ff084c90c4b77295fa9e6ab96f5edbe399532c1
// Origin: 835bbe0ec9554c19521cc4dfc5891b85b6cb6e1f8e4dc2984e3b85c510d3d08c
// Origin: 2b27ddf8a1828629fa05f348c279759f7c52b4e98ab9a4b75293d1097d6ed839
// Origin: 16fc4c55f77c897c3709cba193708e028c03e1c0085627e3f7ffe46dd3e295cc
//! The NEON kernels of the quantization of buffers, from the `MLAS_NEON64_INTRINSICS` branches of the original's
//! `quantize`, `dequantize`, `qladd`, `qlmul`, `qlgavgpool` and `qdwconv`. Each kernel works on whole vectors and
//! returns how many elements it did when the scalar loop of [`super::super`] finishes the rest, which gives the same
//! values; the sum and the product pad their last vector, as the original does.
//!
//! The loads and stores take their addresses from slices cut to the vector's length, so a bad length panics before
//! any access.

use std::arch::aarch64::{
    float32x4_t, int16x8_t, int32x4_t, uint8x8_t, uint8x16_t, vaddl_s8, vaddl_u8, vaddq_f32,
    vaddq_s16, vaddq_s32, vaddq_u16, vaddvq_s32, vaddw_s8, vaddw_s16, vaddw_u8, vcombine_s16,
    vcombine_u8, vcvtq_f32_s32, vdivq_f32, vdup_n_s8, vdup_n_u8, vdupq_n_f32, vdupq_n_s16,
    vdupq_n_s32, vget_high_s16, vget_high_u8, vget_lane_u32, vget_lane_u64, vget_low_s16,
    vget_low_u8, vgetq_lane_s32, vld1_u8, vld1q_f32, vld1q_s32, vld1q_u8, vmlal_high_s16,
    vmlal_s16, vmlaq_s32, vmovl_high_s16, vmovl_s8, vmovl_s16, vmovl_u8, vmovn_s16, vmovn_s32,
    vmull_high_s16, vmull_s16, vmulq_f32, vmulq_s32, vqaddq_s16, vreinterpret_s8_u8,
    vreinterpret_u8_s8, vreinterpret_u32_s8, vreinterpret_u32_u8, vreinterpret_u64_s16,
    vreinterpretq_s16_u16, vsraq_n_s32, vst1q_f32, vst1q_s32, vst1q_u8, vsubl_s8, vsubl_u8,
    vsubq_s16,
};
// Miri does not interpret these instructions (`core::arch` sends them to LLVM's own operations of aarch64); under Miri
// the same results come lane by lane from [`lanes`], which its tests hold to the instructions natively.
#[cfg(not(miri))]
use std::arch::aarch64::{
    vcvtnq_s32_f32, vmaxnmq_f32, vminnmq_f32, vqmovn_s16, vqmovn_s32, vqmovun_s16, vrshlq_s32,
};

#[cfg(miri)]
use lanes::{
    vcvtnq_s32_f32, vmaxnmq_f32, vminnmq_f32, vqmovn_s16, vqmovn_s32, vqmovun_s16, vrshlq_s32,
};

#[cfg(any(miri, test))]
mod lanes;

/// `vqmovn_high_s32` from its two halves, so that it narrows through [`vqmovn_s32`] under Miri too.
#[target_feature(enable = "neon")]
fn vqmovn_high_s32(low: std::arch::aarch64::int16x4_t, a: int32x4_t) -> int16x8_t {
    vcombine_s16(low, vqmovn_s32(a))
}

use super::super::{DepthwiseParams, FixedPoint, Kind, QLinearParams, RowRequant, RowScale};

// ---------------------------------------------------------------------------------------------------------------------
// Loads and stores.

#[target_feature(enable = "neon")]
fn ld_f32(s: &[f32]) -> float32x4_t {
    let s = &s[..4];
    // SAFETY: `s` holds the four values the load reads.
    unsafe { vld1q_f32(s.as_ptr()) }
}

#[target_feature(enable = "neon")]
fn ld_i32(s: &[i32]) -> int32x4_t {
    let s = &s[..4];
    // SAFETY: `s` holds the four values the load reads.
    unsafe { vld1q_s32(s.as_ptr()) }
}

#[target_feature(enable = "neon")]
fn ld8(s: &[u8]) -> uint8x8_t {
    let s = &s[..8];
    // SAFETY: `s` holds the eight bytes the load reads.
    unsafe { vld1_u8(s.as_ptr()) }
}

#[target_feature(enable = "neon")]
fn ld16(s: &[u8]) -> uint8x16_t {
    let s = &s[..16];
    // SAFETY: `s` holds the sixteen bytes the load reads.
    unsafe { vld1q_u8(s.as_ptr()) }
}

#[target_feature(enable = "neon")]
fn st_f32(s: &mut [f32], v: float32x4_t) {
    let s = &mut s[..4];
    // SAFETY: `s` holds the four values the store writes.
    unsafe { vst1q_f32(s.as_mut_ptr(), v) }
}

#[target_feature(enable = "neon")]
fn st_i32(s: &mut [i32], v: int32x4_t) {
    let s = &mut s[..4];
    // SAFETY: `s` holds the four values the store writes.
    unsafe { vst1q_s32(s.as_mut_ptr(), v) }
}

#[target_feature(enable = "neon")]
fn st16(s: &mut [u8], v: uint8x16_t) {
    let s = &mut s[..16];
    // SAFETY: `s` holds the sixteen bytes the store writes.
    unsafe { vst1q_u8(s.as_mut_ptr(), v) }
}

/// A byte vector less its zero point, in 16 bits (`vsubl_s8` or `vsubl_u8`): exact for any zero point of the type.
#[target_feature(enable = "neon")]
fn centre(x: uint8x8_t, zero_point: u8, signed: bool) -> int16x8_t {
    if signed {
        vsubl_s8(vreinterpret_s8_u8(x), vdup_n_s8(zero_point as i8))
    } else {
        vreinterpretq_s16_u16(vsubl_u8(x, vdup_n_u8(zero_point)))
    }
}

/// Eight 16-bit values narrowed with saturation to the type (`vqmovn_s16` or `vqmovun_s16`).
#[target_feature(enable = "neon")]
fn narrow_sat(v: int16x8_t, signed: bool) -> uint8x8_t {
    if signed { vreinterpret_u8_s8(vqmovn_s16(v)) } else { vqmovun_s16(v) }
}

// ---------------------------------------------------------------------------------------------------------------------
// QuantizeLinear.

/// `MlasQuantizeLinearVector`: divided, clamped with `fmaxnm` and `fminnm` (a value that is not a number goes to the
/// low end), converted to the nearest even integer and moved by the zero point.
#[target_feature(enable = "neon")]
fn quantize4(x: float32x4_t, scale: f32, lo: f32, hi: f32, zp: i32) -> int32x4_t {
    let v = vdivq_f32(x, vdupq_n_f32(scale));
    let v = vminnmq_f32(vmaxnmq_f32(v, vdupq_n_f32(lo)), vdupq_n_f32(hi));
    vaddq_s32(vcvtnq_s32_f32(v), vdupq_n_s32(zp))
}

/// `MlasQuantizeLinearKernel`: four values at a time into `out`, the bytes of `input.len()` values of `kind`.
/// Returns the values done.
#[target_feature(enable = "neon")]
pub(super) fn quantize(
    input: &[f32],
    out: &mut [u8],
    kind: Kind,
    scale: f32,
    lo: f32,
    hi: f32,
    zp: i32,
) -> usize {
    let n = input.len() / 4 * 4;
    for i in (0..n).step_by(4) {
        let v = quantize4(ld_f32(&input[i..]), scale, lo, hi, zp);
        // The low bits of each lane, as the original's `uzp1` keeps them.
        let words = vmovn_s32(v);
        match kind {
            Kind::U8 | Kind::I8 => {
                let b =
                    vget_lane_u32::<0>(vreinterpret_u32_s8(vmovn_s16(vcombine_s16(words, words))));
                out[i..i + 4].copy_from_slice(&b.to_le_bytes());
            }
            Kind::U16 | Kind::I16 => {
                let w = vget_lane_u64::<0>(vreinterpret_u64_s16(words));
                out[2 * i..2 * i + 8].copy_from_slice(&w.to_le_bytes());
            }
        }
    }
    n
}

/// `MlasQuantizeLinearInt4Kernel`: four values at a time into two bytes, the even value in the low half. Returns the
/// values done.
#[target_feature(enable = "neon")]
pub(super) fn quantize_int4(
    input: &[f32],
    out: &mut [u8],
    scale: f32,
    lo: f32,
    hi: f32,
    zp: i32,
) -> usize {
    let n = input.len() / 4 * 4;
    for i in (0..n).step_by(4) {
        let v = quantize4(ld_f32(&input[i..]), scale, lo, hi, zp);
        let pack = |a: i32, b: i32| ((a & 0xf) | ((b & 0xf) << 4)) as u8;
        out[i / 2] = pack(vgetq_lane_s32::<0>(v), vgetq_lane_s32::<1>(v));
        out[i / 2 + 1] = pack(vgetq_lane_s32::<2>(v), vgetq_lane_s32::<3>(v));
    }
    n
}

// ---------------------------------------------------------------------------------------------------------------------
// DequantizeLinear.

/// `MlasDequantizeLinearS8Kernel` and `MlasDequantizeLinearU8Kernel`: sixteen values at a time. Returns the values
/// done.
#[target_feature(enable = "neon")]
pub(super) fn dequantize(
    input: &[u8],
    output: &mut [f32],
    signed: bool,
    scale: f32,
    zp: i32,
) -> usize {
    let n = input.len() / 16 * 16;
    let scale = vdupq_n_f32(scale);
    for i in (0..n).step_by(16) {
        let v = ld16(&input[i..]);
        let halves = if signed {
            let z = vdupq_n_s16(zp as i16);
            [
                vsubq_s16(vmovl_s8(vreinterpret_s8_u8(vget_low_u8(v))), z),
                vsubq_s16(vmovl_s8(vreinterpret_s8_u8(vget_high_u8(v))), z),
            ]
        } else {
            let z = vdup_n_u8(zp as u8);
            [
                vreinterpretq_s16_u16(vsubl_u8(vget_low_u8(v), z)),
                vreinterpretq_s16_u16(vsubl_u8(vget_high_u8(v), z)),
            ]
        };
        for (h, half) in halves.into_iter().enumerate() {
            let lo = vcvtq_f32_s32(vmovl_s16(vget_low_s16(half)));
            let hi = vcvtq_f32_s32(vmovl_high_s16(half));
            st_f32(&mut output[i + 8 * h..], vmulq_f32(lo, scale));
            st_f32(&mut output[i + 8 * h + 4..], vmulq_f32(hi, scale));
        }
    }
    n
}

// ---------------------------------------------------------------------------------------------------------------------
// MlasRequantizeOutput.

/// One row of the requantization, four columns at a time. Returns the columns done.
#[target_feature(enable = "neon")]
pub(super) fn requantize_row(
    row: &[i32],
    out: &mut [u8],
    signed: bool,
    r: &RowRequant<'_>,
) -> usize {
    let n = row.len() / 4 * 4;
    let (lo, hi, zp) = (vdupq_n_f32(r.lo), vdupq_n_f32(r.hi), vdupq_n_s32(r.zero_point));
    for j in (0..n).step_by(4) {
        let mut v = ld_i32(&row[j..]);
        if let Some(b) = r.bias {
            v = vaddq_s32(v, ld_i32(&b[j..]));
        }
        let scale = match r.scale {
            RowScale::Tensor(s) => vdupq_n_f32(s),
            RowScale::Column(s) => ld_f32(&s[j..]),
        };
        let f = vminnmq_f32(vmaxnmq_f32(vmulq_f32(vcvtq_f32_s32(v), scale), lo), hi);
        let q = vaddq_s32(vcvtnq_s32_f32(f), zp);
        let words = vqmovn_s32(q);
        let bytes = narrow_sat(vcombine_s16(words, words), signed);
        out[j..j + 4]
            .copy_from_slice(&vget_lane_u32::<0>(vreinterpret_u32_u8(bytes)).to_le_bytes());
    }
    n
}

// ---------------------------------------------------------------------------------------------------------------------
// QLinearAdd.

/// The fixed-point sum of sixteen values (`MlasQLinearAddKernelHelper`): the centred inputs times their
/// multipliers, a 32-bit sum less one when negative (`vsraq_n_s32`), a rounding shift right (`vrshlq_s32`), a
/// saturated narrowing to 16 bits, the output zero point added with saturation and a saturated narrowing to the type.
#[target_feature(enable = "neon")]
fn add16(
    va: uint8x16_t,
    vb: Option<uint8x16_t>,
    scalar_b: int32x4_t,
    k: &AddConstants,
) -> uint8x16_t {
    let half = |a8: uint8x8_t, b8: Option<uint8x8_t>| {
        let a = centre(a8, k.za, k.signed);
        let (lo, hi) = match b8 {
            Some(b8) => {
                let b = centre(b8, k.zb, k.signed);
                (
                    vmlaq_s32(
                        vmulq_s32(vmovl_s16(vget_low_s16(a)), k.ma),
                        vmovl_s16(vget_low_s16(b)),
                        k.mb,
                    ),
                    vmlaq_s32(vmulq_s32(vmovl_high_s16(a), k.ma), vmovl_high_s16(b), k.mb),
                )
            }
            None => (
                vmlaq_s32(scalar_b, vmovl_s16(vget_low_s16(a)), k.ma),
                vmlaq_s32(scalar_b, vmovl_high_s16(a), k.ma),
            ),
        };
        let lo = vrshlq_s32(vsraq_n_s32::<31>(lo, lo), k.shift);
        let hi = vrshlq_s32(vsraq_n_s32::<31>(hi, hi), k.shift);
        narrow_sat(vqaddq_s16(vqmovn_high_s32(vqmovn_s32(lo), hi), k.zc), k.signed)
    };
    let low = half(vget_low_u8(va), vb.map(|v| vget_low_u8(v)));
    let high = half(vget_high_u8(va), vb.map(|v| vget_high_u8(v)));
    vcombine_u8(low, high)
}

struct AddConstants {
    za: u8,
    zb: u8,
    zc: int16x8_t,
    ma: int32x4_t,
    mb: int32x4_t,
    shift: int32x4_t,
    signed: bool,
}

/// `MlasQLinearAddKernelHelper` with the fixed point `f`: sixteen values at a time, the last ones padded with zeros.
#[target_feature(enable = "neon")]
pub(super) fn qlinear_add(
    a: &[u8],
    b: &[u8],
    b_is_scalar: bool,
    signed: bool,
    p: &QLinearParams,
    f: &FixedPoint,
    c: &mut [u8],
) {
    let k = AddConstants {
        za: p.zero_point_a as u8,
        zb: p.zero_point_b as u8,
        zc: vdupq_n_s16(p.zero_point_c as i16),
        ma: vdupq_n_s32(f.multiplier_a),
        mb: vdupq_n_s32(f.multiplier_b),
        shift: vdupq_n_s32(-f.shift),
        signed,
    };
    let scalar_b = if b_is_scalar {
        let byte = |v: u8| if signed { i32::from(v as i8) } else { i32::from(v) };
        vdupq_n_s32((byte(b[0]) - byte(k.zb)).wrapping_mul(f.multiplier_b))
    } else {
        vdupq_n_s32(0)
    };
    let n = a.len();
    let mut i = 0;
    while i < n {
        let len = (n - i).min(16);
        let (mut ta, mut tb, mut tc) = ([0_u8; 16], [0_u8; 16], [0_u8; 16]);
        ta[..len].copy_from_slice(&a[i..i + len]);
        let vb = (!b_is_scalar).then(|| {
            tb[..len].copy_from_slice(&b[i..i + len]);
            ld16(&tb)
        });
        st16(&mut tc, add16(ld16(&ta), vb, scalar_b, &k));
        c[i..i + len].copy_from_slice(&tc[..len]);
        i += len;
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// QLinearMul.

/// `MlasQLinearMulVectorS16`: the exact 32-bit products, scaled and moved by the output zero point in single
/// precision, converted to the nearest even integer with saturation and narrowed to 16 bits with saturation.
#[target_feature(enable = "neon")]
fn mul8(a: int16x8_t, b: int16x8_t, ratio: float32x4_t, zc: float32x4_t) -> int16x8_t {
    let lo =
        vaddq_f32(zc, vmulq_f32(ratio, vcvtq_f32_s32(vmull_s16(vget_low_s16(a), vget_low_s16(b)))));
    let hi = vaddq_f32(zc, vmulq_f32(ratio, vcvtq_f32_s32(vmull_high_s16(a, b))));
    vcombine_s16(vqmovn_s32(vcvtnq_s32_f32(lo)), vqmovn_s32(vcvtnq_s32_f32(hi)))
}

/// `MlasQLinearMulKernel`: sixteen values at a time, the last ones padded with zeros.
#[target_feature(enable = "neon")]
pub(super) fn qlinear_mul(
    a: &[u8],
    b: &[u8],
    b_is_scalar: bool,
    signed: bool,
    p: &QLinearParams,
    c: &mut [u8],
) {
    let ratio = vdupq_n_f32(p.scale_a * p.scale_b / p.scale_c);
    let zc = vdupq_n_f32(p.zero_point_c as f32);
    let (za, zb) = (p.zero_point_a as u8, p.zero_point_b as u8);
    let scalar_b = centre(vdup_n_u8(b[0]), zb, signed);
    let n = a.len();
    let mut i = 0;
    while i < n {
        let len = (n - i).min(16);
        let (mut ta, mut tb, mut tc) = ([0_u8; 16], [0_u8; 16], [0_u8; 16]);
        ta[..len].copy_from_slice(&a[i..i + len]);
        let va = ld16(&ta);
        let (b0, b1) = if b_is_scalar {
            (scalar_b, scalar_b)
        } else {
            tb[..len].copy_from_slice(&b[i..i + len]);
            let vb = ld16(&tb);
            (centre(vget_low_u8(vb), zb, signed), centre(vget_high_u8(vb), zb, signed))
        };
        let lo = mul8(centre(vget_low_u8(va), za, signed), b0, ratio, zc);
        let hi = mul8(centre(vget_high_u8(va), za, signed), b1, ratio, zc);
        st16(&mut tc, vcombine_u8(narrow_sat(lo, signed), narrow_sat(hi, signed)));
        c[i..i + len].copy_from_slice(&tc[..len]);
        i += len;
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// QLinearGlobalAveragePool.

/// Eight bytes widened to 16 bits by the sign of the type.
#[target_feature(enable = "neon")]
fn widen(x: uint8x8_t, signed: bool) -> int16x8_t {
    if signed { vmovl_s8(vreinterpret_s8_u8(x)) } else { vreinterpretq_s16_u16(vmovl_u8(x)) }
}

/// The sum of two byte vectors in 16 bits (`vaddl_s8` or `vaddl_u8`).
#[target_feature(enable = "neon")]
fn add_pair(x: uint8x8_t, y: uint8x8_t, signed: bool) -> int16x8_t {
    if signed {
        vaddl_s8(vreinterpret_s8_u8(x), vreinterpret_s8_u8(y))
    } else {
        vreinterpretq_s16_u16(vaddl_u8(x, y))
    }
}

/// The sums of `sums.len()` images of `image_size` bytes one after the other (`MlasQLinearGlobalAveragePoolNchw`):
/// 32 bytes at a time in 16-bit sums of four, then 8, then the last ones padded with zeros, added to 32 bits.
#[target_feature(enable = "neon")]
pub(super) fn sum_images(
    input: &[u8],
    signed: bool,
    image_size: usize,
    bias: i32,
    sums: &mut [i32],
) {
    for (c, sum) in sums.iter_mut().enumerate() {
        let image = &input[c * image_size..(c + 1) * image_size];
        let mut lo = vdupq_n_s32(0);
        let mut hi = vdupq_n_s32(0);
        let mut add = |v: int16x8_t| {
            lo = vaddw_s16(lo, vget_low_s16(v));
            hi = vaddw_s16(hi, vget_high_s16(v));
        };
        let (chunks, rest) = image.as_chunks::<32>();
        for chunk in chunks {
            let s01 = add_pair(ld8(chunk), ld8(&chunk[8..]), signed);
            let s23 = add_pair(ld8(&chunk[16..]), ld8(&chunk[24..]), signed);
            add(if signed {
                vaddq_s16(s01, s23)
            } else {
                vreinterpretq_s16_u16(vaddq_u16_s16(s01, s23))
            });
        }
        let (eights, tail) = rest.as_chunks::<8>();
        for chunk in eights {
            add(widen(ld8(chunk), signed));
        }
        if !tail.is_empty() {
            let mut t = [0_u8; 8];
            t[..tail.len()].copy_from_slice(tail);
            add(widen(ld8(&t), signed));
        }
        *sum = bias.wrapping_add(vaddvq_s32(vaddq_s32(lo, hi)));
    }
}

/// The 16-bit sum of two unsigned sums of bytes (`vaddq_u16`), as the bits of signed lanes.
#[target_feature(enable = "neon")]
fn vaddq_u16_s16(x: int16x8_t, y: int16x8_t) -> std::arch::aarch64::uint16x8_t {
    vaddq_u16(
        std::arch::aarch64::vreinterpretq_u16_s16(x),
        std::arch::aarch64::vreinterpretq_u16_s16(y),
    )
}

/// The sums of the first `sums.len()` bytes of `rows` rows `stride` bytes apart
/// (`MlasQLinearGlobalAveragePoolNhwcSingleBatch`): eight channels at a time, seven rows at a time in 16-bit sums
/// (`vaddl`, `vaddw`), added to the 32-bit sums that start at the bias. The last channels go through a copy padded
/// with zeros.
#[target_feature(enable = "neon")]
pub(super) fn sum_rows(
    image: &[u8],
    signed: bool,
    rows: usize,
    stride: usize,
    bias: i32,
    sums: &mut [i32],
) {
    let channels = sums.len();
    for c in (0..channels).step_by(8) {
        let width = (channels - c).min(8);
        let load = |r: usize| {
            let row = &image[r * stride + c..r * stride + c + width];
            if width == 8 {
                ld8(row)
            } else {
                let mut t = [0_u8; 8];
                t[..width].copy_from_slice(row);
                ld8(&t)
            }
        };
        let mut lo = vdupq_n_s32(bias);
        let mut hi = vdupq_n_s32(bias);
        let mut r = 0;
        while r < rows {
            let group = (rows - r).min(7);
            let mut s = widen(load(r), signed);
            for g in 1..group {
                let v = load(r + g);
                s = if signed {
                    vaddw_s8(s, vreinterpret_s8_u8(v))
                } else {
                    vreinterpretq_s16_u16(vaddw_u8(std::arch::aarch64::vreinterpretq_u16_s16(s), v))
                };
            }
            lo = vaddw_s16(lo, vget_low_s16(s));
            hi = vaddw_s16(hi, vget_high_s16(s));
            r += group;
        }
        let mut t = [0_i32; 8];
        st_i32(&mut t, lo);
        st_i32(&mut t[4..], hi);
        sums[c..c + width].copy_from_slice(&t[..width]);
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// MlasConvDepthwise.

/// `MlasConvDepthwiseKernel`: eight channels at a time, each product of the centred 16-bit values added in 32 bits
/// (`vmlal_s16`). Returns the channels done.
#[target_feature(enable = "neon")]
pub(super) fn depthwise(
    rows: &[&[u8]],
    filter: &[u8],
    output: &mut [i32],
    p: &DepthwiseParams,
) -> usize {
    let done = p.channels / 8 * 8;
    let (zx, zw) = (p.input_zero_point as u8, p.filter_zero_point as u8);
    for o in 0..p.output_count {
        let taps = &rows[o * p.kernel_size..(o + 1) * p.kernel_size];
        for c in (0..done).step_by(8) {
            let mut acc0 = vdupq_n_s32(0);
            let mut acc1 = vdupq_n_s32(0);
            for (k, row) in taps.iter().enumerate() {
                let x = centre(ld8(&row[c..]), zx, p.input_signed);
                let w = centre(ld8(&filter[k * p.channels + c..]), zw, p.filter_signed);
                acc0 = vmlal_s16(acc0, vget_low_s16(x), vget_low_s16(w));
                acc1 = vmlal_high_s16(acc1, x, w);
            }
            let out = &mut output[o * p.channels + c..];
            st_i32(out, acc0);
            st_i32(&mut out[4..], acc1);
        }
    }
    done
}
