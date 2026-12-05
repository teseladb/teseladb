// Origin: 421ad8f81f5da93c2988c9c14df9f0728e83a5b120b4e951c9899981ea980fa5
// Origin: 3a5771aa3d6782823c34e436692a0ebd35d2e53977f0ae43a1d88688ca6691f4
// Origin: d258da00a56d6d1d9b304b0acd5db4d0707b9547968bd0c4cfcc690d2bdf737e
// Origin: 835bbe0ec9554c19521cc4dfc5891b85b6cb6e1f8e4dc2984e3b85c510d3d08c
// Origin: 2b27ddf8a1828629fa05f348c279759f7c52b4e98ab9a4b75293d1097d6ed839
// Origin: 16fc4c55f77c897c3709cba193708e028c03e1c0085627e3f7ffe46dd3e295cc
// Origin: cfee13d2c2439abfd80e328b37a2cb28997102b5cc19e0378512bc7d4551ee91
// Origin: 216826567814422128d39ccfe4ddcddbfbc0ccfb63e82510218d5b33fb1f2077
// Origin: 7640cf1b48f21e085436f6d636ed2f59f8eb73cb3519016b9a13d6a52f90d421
//! The x86_64 kernels of the quantization of buffers: the `MLAS_SSE2_INTRINSICS` branches of the original's
//! `quantize`, `dequantize`, `qladd`, `qlmul`, `qlgavgpool` and `qdwconv`, its AVX2 sum (`qladd_avx2.cpp`) and
//! depthwise convolution (`qdwconv_avx2.cpp`), and its AVX-512F 8-bit quantization (`quantize_avx512f.cpp`). Each
//! kernel that leaves a tail returns how many elements it did, and the scalar loop of [`super::super`] finishes the
//! rest with the same values; the sum and the product pad their last vector, as the original does.
//!
//! The loads and stores take their addresses from slices cut to the vector's length, so a bad length panics before
//! any access.

use std::arch::x86_64::{
    __m128, __m128i, __m256, __m256i, _mm_add_epi32, _mm_add_ps, _mm_cvtepi8_epi16,
    _mm_cvtepi32_ps, _mm_cvtepu8_epi16, _mm_cvtps_epi32, _mm_cvtsi128_si32, _mm_cvtsi128_si64,
    _mm_div_ps, _mm_loadl_epi64, _mm_loadu_ps, _mm_loadu_si128, _mm_madd_epi16, _mm_max_ps,
    _mm_min_ps, _mm_mul_ps, _mm_mulhi_epi16, _mm_mullo_epi16, _mm_packs_epi16, _mm_packs_epi32,
    _mm_packus_epi16, _mm_set1_epi16, _mm_set1_epi32, _mm_set1_ps, _mm_setzero_si128,
    _mm_slli_epi32, _mm_srai_epi16, _mm_srai_epi32, _mm_srli_epi32, _mm_storeu_ps,
    _mm_storeu_si128, _mm_sub_epi16, _mm_unpackhi_epi8, _mm_unpackhi_epi16, _mm_unpacklo_epi8,
    _mm_unpacklo_epi16, _mm256_add_epi32, _mm256_add_ps, _mm256_cvtepi8_epi16, _mm256_cvtepi32_ps,
    _mm256_cvtepu8_epi16, _mm256_cvtps_epi32, _mm256_fmadd_ps, _mm256_loadu_si256, _mm256_mul_ps,
    _mm256_mulhi_epi16, _mm256_mullo_epi16, _mm256_packs_epi16, _mm256_packs_epi32,
    _mm256_packus_epi16, _mm256_permute2x128_si256, _mm256_set1_epi16, _mm256_set1_ps,
    _mm256_setzero_si256, _mm256_srai_epi32, _mm256_srli_epi32, _mm256_storeu_si256,
    _mm256_sub_epi16, _mm256_unpackhi_epi8, _mm256_unpackhi_epi16, _mm256_unpacklo_epi8,
    _mm256_unpacklo_epi16, _mm512_add_epi32, _mm512_cvtps_epi32, _mm512_div_ps,
    _mm512_mask_cvtepi32_storeu_epi8, _mm512_maskz_loadu_ps, _mm512_max_ps, _mm512_min_ps,
    _mm512_set1_epi32, _mm512_set1_ps,
};

use super::super::{DepthwiseParams, Kind, QLinearParams, RowRequant, RowScale};

// ---------------------------------------------------------------------------------------------------------------------
// Loads and stores.

#[target_feature(enable = "sse2")]
fn ld_ps(s: &[f32]) -> __m128 {
    let s = &s[..4];
    // SAFETY: `s` holds the four values the load reads; the load takes any alignment.
    unsafe { _mm_loadu_ps(s.as_ptr()) }
}

#[target_feature(enable = "sse2")]
fn ld_i32(s: &[i32]) -> __m128i {
    let s = &s[..4];
    // SAFETY: `s` holds the sixteen bytes the load reads; the load takes any alignment.
    unsafe { _mm_loadu_si128(s.as_ptr().cast()) }
}

#[target_feature(enable = "sse2")]
fn ld8(s: &[u8]) -> __m128i {
    let s = &s[..8];
    // SAFETY: `s` holds the eight bytes the load reads.
    unsafe { _mm_loadl_epi64(s.as_ptr().cast()) }
}

#[target_feature(enable = "sse2")]
fn ld16(s: &[u8]) -> __m128i {
    let s = &s[..16];
    // SAFETY: `s` holds the sixteen bytes the load reads; the load takes any alignment.
    unsafe { _mm_loadu_si128(s.as_ptr().cast()) }
}

#[target_feature(enable = "sse2")]
fn st_ps(s: &mut [f32], v: __m128) {
    let s = &mut s[..4];
    // SAFETY: `s` holds the four values the store writes.
    unsafe { _mm_storeu_ps(s.as_mut_ptr(), v) }
}

#[target_feature(enable = "sse2")]
fn st_i32(s: &mut [i32], v: __m128i) {
    let s = &mut s[..4];
    // SAFETY: `s` holds the sixteen bytes the store writes.
    unsafe { _mm_storeu_si128(s.as_mut_ptr().cast(), v) }
}

#[target_feature(enable = "sse2")]
fn st16(s: &mut [u8], v: __m128i) {
    let s = &mut s[..16];
    // SAFETY: `s` holds the sixteen bytes the store writes.
    unsafe { _mm_storeu_si128(s.as_mut_ptr().cast(), v) }
}

#[target_feature(enable = "avx2")]
fn ld32(s: &[u8]) -> __m256i {
    let s = &s[..32];
    // SAFETY: `s` holds the 32 bytes the load reads; the load takes any alignment.
    unsafe { _mm256_loadu_si256(s.as_ptr().cast()) }
}

#[target_feature(enable = "avx2")]
fn st32(s: &mut [u8], v: __m256i) {
    let s = &mut s[..32];
    // SAFETY: `s` holds the 32 bytes the store writes.
    unsafe { _mm256_storeu_si256(s.as_mut_ptr().cast(), v) }
}

#[target_feature(enable = "avx2")]
fn st_i32x8(s: &mut [i32], v: __m256i) {
    let s = &mut s[..8];
    // SAFETY: `s` holds the 32 bytes the store writes.
    unsafe { _mm256_storeu_si256(s.as_mut_ptr().cast(), v) }
}

/// The 32-bit integers of a vector narrowed to bytes with the saturation of the type (`packs` or `packus` twice):
/// the four bytes in the low lane.
#[target_feature(enable = "sse2")]
fn pack_bytes(v: __m128i, signed: bool) -> __m128i {
    if signed {
        _mm_packs_epi16(_mm_packs_epi32(v, v), _mm_packs_epi32(v, v))
    } else {
        let w = _mm_packus_epi16(v, v);
        _mm_packus_epi16(w, w)
    }
}

/// Eight 16-bit integers narrowed to bytes with the saturation of the type (`MlasPackS16_128`).
#[target_feature(enable = "sse2")]
fn pack_s16(a: __m128i, b: __m128i, signed: bool) -> __m128i {
    if signed { _mm_packs_epi16(a, b) } else { _mm_packus_epi16(a, b) }
}

/// The four low bytes of a vector.
#[target_feature(enable = "sse2")]
fn low4(v: __m128i) -> [u8; 4] {
    _mm_cvtsi128_si32(v).to_le_bytes()
}

// ---------------------------------------------------------------------------------------------------------------------
// QuantizeLinear.

/// `MlasQuantizeLinearVector`: divided, clamped with `maxps` and `minps` (a value that is not a number goes to the
/// low end, the operand `maxps` keeps), converted with `cvtps2dq` and moved by the zero point.
#[target_feature(enable = "sse2")]
fn quantize4(x: __m128, scale: f32, lo: f32, hi: f32, zp: i32) -> __m128i {
    let v = _mm_div_ps(x, _mm_set1_ps(scale));
    let v = _mm_min_ps(_mm_max_ps(v, _mm_set1_ps(lo)), _mm_set1_ps(hi));
    _mm_add_epi32(_mm_cvtps_epi32(v), _mm_set1_epi32(zp))
}

/// `MlasQuantizeLinearKernel`: four values at a time into `out`, the bytes of `input.len()` values of `kind`, with
/// the packs of `MlasQuantizeLinearPackBytes` (the SSE2 form for `u16`). Returns the values done.
#[target_feature(enable = "sse2")]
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
        let v = quantize4(ld_ps(&input[i..]), scale, lo, hi, zp);
        match kind {
            Kind::U8 | Kind::I8 => {
                out[i..i + 4].copy_from_slice(&low4(pack_bytes(v, kind == Kind::I8)))
            }
            Kind::U16 | Kind::I16 => {
                let v = if kind == Kind::U16 {
                    _mm_srai_epi32::<16>(_mm_slli_epi32::<16>(v))
                } else {
                    v
                };
                let w = _mm_cvtsi128_si64(_mm_packs_epi32(v, v));
                out[2 * i..2 * i + 8].copy_from_slice(&w.to_le_bytes());
            }
        }
    }
    n
}

/// `MlasQuantizeLinearInt4Kernel`: four values at a time into two bytes, the even value in the low half. Returns the
/// values done.
#[target_feature(enable = "sse2")]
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
        let mut v = [0_i32; 4];
        st_i32(&mut v, quantize4(ld_ps(&input[i..]), scale, lo, hi, zp));
        let pack = |a: i32, b: i32| ((a & 0xf) | ((b & 0xf) << 4)) as u8;
        out[i / 2] = pack(v[0], v[1]);
        out[i / 2 + 1] = pack(v[2], v[3]);
    }
    n
}

/// `MlasQuantizeLinearAvx512F`: sixteen values at a time, the last ones through a mask; each 32-bit integer stored
/// as its low byte (`vpmovdb`). Returns the values done, all of them.
#[target_feature(enable = "avx512f")]
pub(super) fn quantize_avx512f(
    input: &[f32],
    out: &mut [u8],
    scale: f32,
    lo: f32,
    hi: f32,
    zp: i32,
) -> usize {
    let n = input.len();
    let mut i = 0;
    while i < n {
        let len = (n - i).min(16);
        let mask = ((1_u32 << len) - 1) as u16;
        let src = &input[i..i + len];
        let dst = &mut out[i..i + len];
        // SAFETY: the mask reads only the `len` values of `src`.
        let x = unsafe { _mm512_maskz_loadu_ps(mask, src.as_ptr()) };
        let v = _mm512_min_ps(
            _mm512_max_ps(_mm512_div_ps(x, _mm512_set1_ps(scale)), _mm512_set1_ps(lo)),
            _mm512_set1_ps(hi),
        );
        let q = _mm512_add_epi32(_mm512_cvtps_epi32(v), _mm512_set1_epi32(zp));
        // SAFETY: the mask writes only the `len` bytes of `dst`.
        unsafe { _mm512_mask_cvtepi32_storeu_epi8(dst.as_mut_ptr().cast(), mask, q) };
        i += len;
    }
    n
}

// ---------------------------------------------------------------------------------------------------------------------
// DequantizeLinear.

/// `MlasDequantizeLinearS8Kernel` and `MlasDequantizeLinearU8Kernel`: sixteen values at a time, widened and centred
/// in 16 bits, then in 32 bits, converted and scaled. Returns the values done.
#[target_feature(enable = "sse2")]
pub(super) fn dequantize(
    input: &[u8],
    output: &mut [f32],
    signed: bool,
    scale: f32,
    zp: i32,
) -> usize {
    let n = input.len() / 16 * 16;
    let scale = _mm_set1_ps(scale);
    let z = _mm_set1_epi16(zp as i16);
    let zero = _mm_setzero_si128();
    for i in (0..n).step_by(16) {
        let v = ld16(&input[i..]);
        // The high byte of each widened value: the sign of a signed byte, zero for an unsigned one.
        let ext = if signed { sign_mask8(v) } else { zero };
        let halves = [
            _mm_sub_epi16(_mm_unpacklo_epi8(v, ext), z),
            _mm_sub_epi16(_mm_unpackhi_epi8(v, ext), z),
        ];
        for (h, half) in halves.into_iter().enumerate() {
            let sign = sign_mask16(half);
            let lo = _mm_cvtepi32_ps(_mm_unpacklo_epi16(half, sign));
            let hi = _mm_cvtepi32_ps(_mm_unpackhi_epi16(half, sign));
            st_ps(&mut output[i + 8 * h..], _mm_mul_ps(lo, scale));
            st_ps(&mut output[i + 8 * h + 4..], _mm_mul_ps(hi, scale));
        }
    }
    n
}

/// All ones in each byte that is negative (`_mm_cmpgt_epi8(0, v)`).
#[target_feature(enable = "sse2")]
fn sign_mask8(v: __m128i) -> __m128i {
    std::arch::x86_64::_mm_cmpgt_epi8(_mm_setzero_si128(), v)
}

/// All ones in each 16-bit lane that is negative (`_mm_cmpgt_epi16(0, v)`).
#[target_feature(enable = "sse2")]
fn sign_mask16(v: __m128i) -> __m128i {
    std::arch::x86_64::_mm_cmpgt_epi16(_mm_setzero_si128(), v)
}

// ---------------------------------------------------------------------------------------------------------------------
// MlasRequantizeOutput.

/// One row of the requantization, four columns at a time. Returns the columns done.
#[target_feature(enable = "sse2")]
pub(super) fn requantize_row(
    row: &[i32],
    out: &mut [u8],
    signed: bool,
    r: &RowRequant<'_>,
) -> usize {
    let n = row.len() / 4 * 4;
    let (lo, hi, zp) = (_mm_set1_ps(r.lo), _mm_set1_ps(r.hi), _mm_set1_epi32(r.zero_point));
    for j in (0..n).step_by(4) {
        let mut v = ld_i32(&row[j..]);
        if let Some(b) = r.bias {
            v = _mm_add_epi32(v, ld_i32(&b[j..]));
        }
        let scale = match r.scale {
            RowScale::Tensor(s) => _mm_set1_ps(s),
            RowScale::Column(s) => ld_ps(&s[j..]),
        };
        let f = _mm_min_ps(_mm_max_ps(_mm_mul_ps(_mm_cvtepi32_ps(v), scale), lo), hi);
        let q = _mm_add_epi32(_mm_cvtps_epi32(f), zp);
        out[j..j + 4].copy_from_slice(&low4(pack_bytes(q, signed)));
    }
    n
}

// ---------------------------------------------------------------------------------------------------------------------
// QLinearAdd.

/// Bytes moved to the top of 32-bit lanes and shifted back down with the sign of the type (`MlasShiftRightInt32`).
#[target_feature(enable = "sse2")]
fn shift24(v: __m128i, signed: bool) -> __m128i {
    if signed { _mm_srai_epi32::<24>(v) } else { _mm_srli_epi32::<24>(v) }
}

/// Eight bytes as two vectors of single-precision values (the unpacks of `MlasQLinearAddKernelHelper`).
#[target_feature(enable = "sse2")]
fn bytes_to_ps(x: __m128i, signed: bool) -> (__m128, __m128) {
    let w = _mm_unpacklo_epi8(x, x);
    (
        _mm_cvtepi32_ps(shift24(_mm_unpacklo_epi16(w, w), signed)),
        _mm_cvtepi32_ps(shift24(_mm_unpackhi_epi16(w, w), signed)),
    )
}

/// The constant part of the sum: `zc - (ra·za + rb·zb)`, with `b·rb` added when `b` is one value.
fn add_fixed_part(p: &QLinearParams, b_scalar: Option<f32>) -> (f32, f32, f32) {
    let ratio_a = p.scale_a / p.scale_c;
    let ratio_b = p.scale_b / p.scale_c;
    let fixed =
        p.zero_point_c as f32 - (ratio_a * p.zero_point_a as f32 + ratio_b * p.zero_point_b as f32);
    let fixed = b_scalar.map_or(fixed, |b| fixed + b * ratio_b);
    (fixed, ratio_a, ratio_b)
}

/// The value of the single `b` of a sum, as `(float)*InputB` gives it.
fn scalar_value(b: u8, signed: bool) -> f32 {
    if signed { f32::from(b as i8) } else { f32::from(b) }
}

/// `MlasQLinearAddKernelHelper` of SSE2: eight values at a time, the last ones padded with zeros; each value
/// `fixed + a·ra + b·rb` in single precision, converted with `cvtps2dq` and packed with saturation.
#[target_feature(enable = "sse2")]
pub(super) fn qlinear_add_sse2(
    a: &[u8],
    b: &[u8],
    b_is_scalar: bool,
    signed: bool,
    p: &QLinearParams,
    c: &mut [u8],
) {
    let (fixed, ra, rb) = add_fixed_part(p, b_is_scalar.then(|| scalar_value(b[0], signed)));
    let (fixed, ra, rb) = (_mm_set1_ps(fixed), _mm_set1_ps(ra), _mm_set1_ps(rb));
    let n = a.len();
    let mut i = 0;
    while i < n {
        let len = (n - i).min(8);
        let (mut ta, mut tb, mut tc) = ([0_u8; 8], [0_u8; 8], [0_u8; 16]);
        ta[..len].copy_from_slice(&a[i..i + len]);
        let (a_lo, a_hi) = bytes_to_ps(ld8(&ta), signed);
        let (r_lo, r_hi) = if b_is_scalar {
            (_mm_add_ps(fixed, _mm_mul_ps(a_lo, ra)), _mm_add_ps(fixed, _mm_mul_ps(a_hi, ra)))
        } else {
            tb[..len].copy_from_slice(&b[i..i + len]);
            let (b_lo, b_hi) = bytes_to_ps(ld8(&tb), signed);
            (
                _mm_add_ps(_mm_add_ps(fixed, _mm_mul_ps(a_lo, ra)), _mm_mul_ps(b_lo, rb)),
                _mm_add_ps(_mm_add_ps(fixed, _mm_mul_ps(a_hi, ra)), _mm_mul_ps(b_hi, rb)),
            )
        };
        let w = _mm_packs_epi32(_mm_cvtps_epi32(r_lo), _mm_cvtps_epi32(r_hi));
        st16(&mut tc, pack_s16(w, w, signed));
        c[i..i + len].copy_from_slice(&tc[..len]);
        i += len;
    }
}

/// Bytes moved to the top of 32-bit lanes and shifted back down with the sign of the type (`MlasShiftRight24Epi32`).
#[target_feature(enable = "avx2")]
fn shift24_256(v: __m256i, signed: bool) -> __m256i {
    if signed { _mm256_srai_epi32::<24>(v) } else { _mm256_srli_epi32::<24>(v) }
}

/// The 32 bytes of a vector as four vectors of single-precision values, in the per-lane order of the unpacks.
#[target_feature(enable = "avx2")]
fn bytes_to_ps256(x: __m256i, signed: bool) -> [__m256; 4] {
    let lo = _mm256_unpacklo_epi8(x, x);
    let hi = _mm256_unpackhi_epi8(x, x);
    [
        _mm256_cvtepi32_ps(shift24_256(_mm256_unpacklo_epi16(lo, lo), signed)),
        _mm256_cvtepi32_ps(shift24_256(_mm256_unpackhi_epi16(lo, lo), signed)),
        _mm256_cvtepi32_ps(shift24_256(_mm256_unpacklo_epi16(hi, hi), signed)),
        _mm256_cvtepi32_ps(shift24_256(_mm256_unpackhi_epi16(hi, hi), signed)),
    ]
}

/// `MlasQLinearAddKernelAvx2Helper`: 32 values at a time, the last ones padded; each value `b·rb + fixed` and then
/// `a·ra +` that with fused products (`vfmadd`), converted with `cvtps2dq` and packed with saturation. The packs
/// undo the per-lane order of the unpacks.
#[target_feature(enable = "avx2,fma")]
pub(super) fn qlinear_add_avx2(
    a: &[u8],
    b: &[u8],
    b_is_scalar: bool,
    signed: bool,
    p: &QLinearParams,
    c: &mut [u8],
) {
    let ratio_b = p.scale_b / p.scale_c;
    let (fixed, ra, rb) = add_fixed_part(p, None);
    let fixed = if b_is_scalar {
        _mm256_add_ps(
            _mm256_set1_ps(fixed),
            _mm256_mul_ps(_mm256_set1_ps(scalar_value(b[0], signed)), _mm256_set1_ps(ratio_b)),
        )
    } else {
        _mm256_set1_ps(fixed)
    };
    let (ra, rb) = (_mm256_set1_ps(ra), _mm256_set1_ps(rb));
    let n = a.len();
    let mut i = 0;
    while i < n {
        let len = (n - i).min(32);
        let (mut ta, mut tb, mut tc) = ([0_u8; 32], [0_u8; 32], [0_u8; 32]);
        ta[..len].copy_from_slice(&a[i..i + len]);
        let va = bytes_to_ps256(ld32(&ta), signed);
        let start = if b_is_scalar {
            [fixed; 4]
        } else {
            tb[..len].copy_from_slice(&b[i..i + len]);
            bytes_to_ps256(ld32(&tb), signed).map(|vb| _mm256_fmadd_ps(vb, rb, fixed))
        };
        let r: [__m256i; 4] =
            std::array::from_fn(|k| _mm256_cvtps_epi32(_mm256_fmadd_ps(va[k], ra, start[k])));
        let w02 = _mm256_packs_epi32(r[0], r[1]);
        let w13 = _mm256_packs_epi32(r[2], r[3]);
        let v = if signed { _mm256_packs_epi16(w02, w13) } else { _mm256_packus_epi16(w02, w13) };
        st32(&mut tc, v);
        c[i..i + len].copy_from_slice(&tc[..len]);
        i += len;
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// QLinearMul.

/// Eight bytes of a half widened to 16 bits by the sign of the type and centred (`MlasExtendToS16Debias`).
#[target_feature(enable = "sse2")]
fn extend_debias(x: __m128i, high: bool, signed: bool, zp: __m128i) -> __m128i {
    let e = match (signed, high) {
        (false, false) => _mm_unpacklo_epi8(x, _mm_setzero_si128()),
        (false, true) => _mm_unpackhi_epi8(x, _mm_setzero_si128()),
        (true, false) => _mm_srai_epi16::<8>(_mm_unpacklo_epi8(x, x)),
        (true, true) => _mm_srai_epi16::<8>(_mm_unpackhi_epi8(x, x)),
    };
    _mm_sub_epi16(e, zp)
}

/// `MlasQLinearMulVectorS16`: the exact 32-bit products from `pmullw` and `pmulhw`, scaled and moved by the output
/// zero point in single precision, converted with `cvtps2dq` and packed to 16 bits with saturation.
#[target_feature(enable = "sse2")]
fn mul8(a: __m128i, b: __m128i, ratio: __m128, zc: __m128) -> __m128i {
    let lo = _mm_mullo_epi16(a, b);
    let hi = _mm_mulhi_epi16(a, b);
    let r_lo = _mm_cvtps_epi32(_mm_add_ps(
        _mm_mul_ps(_mm_cvtepi32_ps(_mm_unpacklo_epi16(lo, hi)), ratio),
        zc,
    ));
    let r_hi = _mm_cvtps_epi32(_mm_add_ps(
        _mm_mul_ps(_mm_cvtepi32_ps(_mm_unpackhi_epi16(lo, hi)), ratio),
        zc,
    ));
    _mm_packs_epi32(r_lo, r_hi)
}

/// `MlasQLinearMulKernel` of SSE2: sixteen values at a time, the last ones padded with zeros.
#[target_feature(enable = "sse2")]
pub(super) fn qlinear_mul(
    a: &[u8],
    b: &[u8],
    b_is_scalar: bool,
    signed: bool,
    p: &QLinearParams,
    c: &mut [u8],
) {
    let za = _mm_set1_epi16(p.zero_point_a as i16);
    let zb = _mm_set1_epi16(p.zero_point_b as i16);
    let zc = _mm_set1_ps(p.zero_point_c as f32);
    let ratio = _mm_set1_ps(p.scale_a * p.scale_b / p.scale_c);
    let scalar_b = _mm_sub_epi16(_mm_set1_epi16(scalar_value(b[0], signed) as i16), zb);
    let n = a.len();
    let mut i = 0;
    while i < n {
        let len = (n - i).min(16);
        let (mut ta, mut tb, mut tc) = ([0_u8; 16], [0_u8; 16], [0_u8; 16]);
        ta[..len].copy_from_slice(&a[i..i + len]);
        let va = ld16(&ta);
        let (b_lo, b_hi) = if b_is_scalar {
            (scalar_b, scalar_b)
        } else {
            tb[..len].copy_from_slice(&b[i..i + len]);
            let vb = ld16(&tb);
            (extend_debias(vb, false, signed, zb), extend_debias(vb, true, signed, zb))
        };
        let lo = mul8(extend_debias(va, false, signed, za), b_lo, ratio, zc);
        let hi = mul8(extend_debias(va, true, signed, za), b_hi, ratio, zc);
        st16(&mut tc, pack_s16(lo, hi, signed));
        c[i..i + len].copy_from_slice(&tc[..len]);
        i += len;
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// QLinearGlobalAveragePool.

/// Eight bytes widened to 16 bits by the sign of the type.
#[target_feature(enable = "sse2")]
fn widen8(x: __m128i, signed: bool) -> __m128i {
    if signed {
        _mm_srai_epi16::<8>(_mm_unpacklo_epi8(x, x))
    } else {
        _mm_unpacklo_epi8(x, _mm_setzero_si128())
    }
}

/// The wrapping sum of the four lanes.
#[target_feature(enable = "sse2")]
fn lanes_sum(v: __m128i) -> i32 {
    let mut t = [0_i32; 4];
    st_i32(&mut t, v);
    t.iter().fold(0_i32, |s, &x| s.wrapping_add(x))
}

/// The sums of `sums.len()` images of `image_size` bytes one after the other (`MlasQLinearGlobalAveragePoolNchw`):
/// eight bytes at a time widened to 16 bits and added in pairs to 32 bits (`pmaddwd` by ones), the last ones padded
/// with zeros.
#[target_feature(enable = "sse2")]
pub(super) fn sum_images(
    input: &[u8],
    signed: bool,
    image_size: usize,
    bias: i32,
    sums: &mut [i32],
) {
    let ones = _mm_set1_epi16(1);
    for (c, sum) in sums.iter_mut().enumerate() {
        let image = &input[c * image_size..(c + 1) * image_size];
        let mut acc = _mm_setzero_si128();
        let (chunks, tail) = image.as_chunks::<8>();
        for chunk in chunks {
            acc = _mm_add_epi32(acc, _mm_madd_epi16(widen8(ld8(chunk), signed), ones));
        }
        if !tail.is_empty() {
            let mut t = [0_u8; 8];
            t[..tail.len()].copy_from_slice(tail);
            acc = _mm_add_epi32(acc, _mm_madd_epi16(widen8(ld8(&t), signed), ones));
        }
        *sum = bias.wrapping_add(lanes_sum(acc));
    }
}

/// The sums of the first `sums.len()` bytes of `rows` rows `stride` bytes apart
/// (`MlasQLinearGlobalAveragePoolNhwcSingleBatch`): eight channels at a time, each row widened to 32 bits and added
/// to the sums that start at the bias. The last channels go through a copy padded with zeros.
#[target_feature(enable = "sse2")]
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
        let mut lo = _mm_set1_epi32(bias);
        let mut hi = _mm_set1_epi32(bias);
        for r in 0..rows {
            let row = &image[r * stride + c..r * stride + c + width];
            let v = if width == 8 {
                ld8(row)
            } else {
                let mut t = [0_u8; 8];
                t[..width].copy_from_slice(row);
                ld8(&t)
            };
            let w = widen8(v, signed);
            lo = _mm_add_epi32(lo, _mm_srai_epi32::<16>(_mm_unpacklo_epi16(w, w)));
            hi = _mm_add_epi32(hi, _mm_srai_epi32::<16>(_mm_unpackhi_epi16(w, w)));
        }
        let mut t = [0_i32; 8];
        st_i32(&mut t, lo);
        st_i32(&mut t[4..], hi);
        sums[c..c + width].copy_from_slice(&t[..width]);
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// MlasConvDepthwise.

/// `MlasConvDepthwiseKernel` of SSE2: eight channels at a time, each byte widened and centred in 16 bits, the exact
/// 32-bit products from `pmullw` and `pmulhw` added in 32 bits. Returns the channels done.
#[target_feature(enable = "sse2")]
pub(super) fn depthwise_sse2(
    rows: &[&[u8]],
    filter: &[u8],
    output: &mut [i32],
    p: &DepthwiseParams,
) -> usize {
    let done = p.channels / 8 * 8;
    let zx = _mm_set1_epi16(p.input_zero_point as i16);
    let zw = _mm_set1_epi16(p.filter_zero_point as i16);
    for o in 0..p.output_count {
        let taps = &rows[o * p.kernel_size..(o + 1) * p.kernel_size];
        for c in (0..done).step_by(8) {
            let mut acc0 = _mm_setzero_si128();
            let mut acc1 = _mm_setzero_si128();
            for (k, row) in taps.iter().enumerate() {
                let x = _mm_sub_epi16(widen8(ld8(&row[c..]), p.input_signed), zx);
                let w =
                    _mm_sub_epi16(widen8(ld8(&filter[k * p.channels + c..]), p.filter_signed), zw);
                let lo = _mm_mullo_epi16(x, w);
                let hi = _mm_mulhi_epi16(x, w);
                acc0 = _mm_add_epi32(acc0, _mm_unpacklo_epi16(lo, hi));
                acc1 = _mm_add_epi32(acc1, _mm_unpackhi_epi16(lo, hi));
            }
            let out = &mut output[o * p.channels + c..];
            st_i32(out, acc0);
            st_i32(&mut out[4..], acc1);
        }
    }
    done
}

/// `MlasConvDepthwiseKernelAvx2`: sixteen channels at a time in 256 bits, then eight in 128, each byte widened
/// (`vpmovsxbw`, `vpmovzxbw`) and centred, the exact products added in 32 bits and put back in channel order
/// (`vperm2i128`). Returns the channels done.
#[target_feature(enable = "avx2")]
pub(super) fn depthwise_avx2(
    rows: &[&[u8]],
    filter: &[u8],
    output: &mut [i32],
    p: &DepthwiseParams,
) -> usize {
    let sixteen = p.channels / 16 * 16;
    let done = p.channels / 8 * 8;
    let zx = _mm256_set1_epi16(p.input_zero_point as i16);
    let zw = _mm256_set1_epi16(p.filter_zero_point as i16);
    let widen16 = |v: __m128i, signed: bool| {
        if signed { _mm256_cvtepi8_epi16(v) } else { _mm256_cvtepu8_epi16(v) }
    };
    let widen =
        |v: __m128i, signed: bool| if signed { _mm_cvtepi8_epi16(v) } else { _mm_cvtepu8_epi16(v) };
    for o in 0..p.output_count {
        let taps = &rows[o * p.kernel_size..(o + 1) * p.kernel_size];
        for c in (0..sixteen).step_by(16) {
            let mut acc0 = _mm256_setzero_si256();
            let mut acc1 = _mm256_setzero_si256();
            for (k, row) in taps.iter().enumerate() {
                let x = _mm256_sub_epi16(widen16(ld16(&row[c..]), p.input_signed), zx);
                let w = _mm256_sub_epi16(
                    widen16(ld16(&filter[k * p.channels + c..]), p.filter_signed),
                    zw,
                );
                let lo = _mm256_mullo_epi16(x, w);
                let hi = _mm256_mulhi_epi16(x, w);
                acc0 = _mm256_add_epi32(acc0, _mm256_unpacklo_epi16(lo, hi));
                acc1 = _mm256_add_epi32(acc1, _mm256_unpackhi_epi16(lo, hi));
            }
            let out = &mut output[o * p.channels + c..];
            st_i32x8(out, _mm256_permute2x128_si256::<0x20>(acc0, acc1));
            st_i32x8(&mut out[8..], _mm256_permute2x128_si256::<0x31>(acc0, acc1));
        }
        for c in (sixteen..done).step_by(8) {
            let mut acc0 = _mm_setzero_si128();
            let mut acc1 = _mm_setzero_si128();
            let (zx, zw) = (
                _mm_set1_epi16(p.input_zero_point as i16),
                _mm_set1_epi16(p.filter_zero_point as i16),
            );
            for (k, row) in taps.iter().enumerate() {
                let x = _mm_sub_epi16(widen(ld8(&row[c..]), p.input_signed), zx);
                let w =
                    _mm_sub_epi16(widen(ld8(&filter[k * p.channels + c..]), p.filter_signed), zw);
                let lo = _mm_mullo_epi16(x, w);
                let hi = _mm_mulhi_epi16(x, w);
                acc0 = _mm_add_epi32(acc0, _mm_unpacklo_epi16(lo, hi));
                acc1 = _mm_add_epi32(acc1, _mm_unpackhi_epi16(lo, hi));
            }
            let out = &mut output[o * p.channels + c..];
            st_i32(out, acc0);
            st_i32(&mut out[4..], acc1);
        }
    }
    done
}
