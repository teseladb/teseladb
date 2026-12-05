// Origin: 89fa727f7d2a1e8b87583cccc0044d5fbe981ed1546729249e5a9d708b991c6b
// Origin: d9286901c31da94d100fece9be00fb4a7caaced1ce2a144a3e46dd0e306fe52b
// Origin: e62ffb048131d8998c86efdd7a3be6a2df94469689af86a5958f62708ef1c58a
//! Conversions between 16-bit floats and `f32` (`cast.cpp`, `cast_kernel_neon.cpp` and the F16C kernels of
//! `sqnbitgemm_kernel_avx2.cpp`): the importer turns the 16-bit tensors of a model into `f32` with them. The element
//! loop converts each value exactly one way and rounds to the nearest even the other; the NEON kernel converts four at
//! a time with `FCVTL` and `FCVTN`, partial vectors at the ends included, and the F16C kernel sixteen (or eight) at a
//! time with `VCVTPH2PS` and `VCVTPS2PH`, the rest with the element loop. The instructions give the loop's bits but
//! for one case: a signaling NaN of 16 bits comes out of them quiet.
//!
//! The original builds its NEON kernel for AArch64 except Apple's (a limit of that build, not of the instructions);
//! here every AArch64 CPU runs it. The NEON intrinsics of these conversions take the 16-bit float type, which stable
//! Rust does not have, so the instructions are written in `asm!`; the F16C intrinsics take integer vectors and are
//! stable. Under Miri, which interprets no `asm!`, the NEON conversions run the element loop with the instructions'
//! NaN rule, so that the kernel around them is still checked.
#![allow(unsafe_code)]

use crate::platform::FloatKernel;

/// The quiet bit of an `f32` NaN.
#[cfg(all(miri, target_arch = "aarch64"))]
const QUIET: u32 = 0x0040_0000;

/// 16-bit floats to `f32` with the kernel the original gives `kernel`'s CPU.
pub(super) fn halves_to_floats(kernel: FloatKernel, input: &[u16], output: &mut [f32]) {
    #[cfg(target_arch = "aarch64")]
    if let Some(t) = super::lanes::Neon::new(kernel) {
        neon::halves_to_floats(t, input, output);
        return;
    }
    #[cfg(target_arch = "x86_64")]
    if let Some(t) = f16c::F16c::new(kernel) {
        t.halves_to_floats(input, output);
        return;
    }
    let _ = kernel;
    halves_to_floats_loop(input, output);
}

/// `f32` to 16-bit floats with the kernel the original gives `kernel`'s CPU.
pub(super) fn floats_to_halves(kernel: FloatKernel, input: &[f32], output: &mut [u16]) {
    #[cfg(target_arch = "aarch64")]
    if let Some(t) = super::lanes::Neon::new(kernel) {
        neon::floats_to_halves(t, input, output);
        return;
    }
    #[cfg(target_arch = "x86_64")]
    if let Some(t) = f16c::F16c::new(kernel) {
        t.floats_to_halves(input, output);
        return;
    }
    let _ = kernel;
    floats_to_halves_loop(input, output);
}

/// The element loop of `cast.cpp`.
fn halves_to_floats_loop(input: &[u16], output: &mut [f32]) {
    for (o, &h) in output.iter_mut().zip(input) {
        *o = half_to_float(h);
    }
}

/// The element loop of `cast.cpp`.
fn floats_to_halves_loop(input: &[f32], output: &mut [u16]) {
    for (o, &f) in output.iter_mut().zip(input) {
        *o = float_to_half(f);
    }
}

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

/// A 16-bit float to `f32` as the conversion instructions give it: [`half_to_float`], with a NaN made quiet.
#[cfg(all(miri, target_arch = "aarch64"))]
fn half_to_float_quiet(h: u16) -> f32 {
    let f = half_to_float(h);
    if f.is_nan() { f32::from_bits(f.to_bits() | QUIET) } else { f }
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

#[cfg(target_arch = "aarch64")]
mod neon {
    //! `MlasCastF16ToF32KernelNeon` and `MlasCastF32ToF16KernelNeon`. The leading elements up to the source's
    //! alignment (8 bytes for the halves, 16 for the floats) go through one partial vector, then eight at a time,
    //! then four, then one partial vector for the rest; the partial vectors pad with zeros and keep their used lanes.

    use super::super::lanes::Neon;

    /// Four halves to four floats with `FCVTL`.
    #[cfg(not(miri))]
    fn widen(_: Neon, h: [u16; 4]) -> [f32; 4] {
        use std::arch::aarch64::{float32x4_t, vld1_u16, vst1q_f32};
        use std::arch::asm;
        let mut out = [0.0f32; 4];
        // SAFETY: a `Neon` proves the CPU has NEON (the lanes module); `h` holds the four elements loaded and `out`
        // the four stored; the instruction reads and writes registers only.
        unsafe {
            let v = vld1_u16(h.as_ptr());
            let f: float32x4_t;
            asm!(
                "fcvtl {f:v}.4s, {v:v}.4h",
                v = in(vreg) v,
                f = lateout(vreg) f,
                options(pure, nomem, nostack, preserves_flags)
            );
            vst1q_f32(out.as_mut_ptr(), f);
        }
        out
    }

    /// Four floats to four halves with `FCVTN`.
    #[cfg(not(miri))]
    fn narrow(_: Neon, f: [f32; 4]) -> [u16; 4] {
        use std::arch::aarch64::{uint16x4_t, vld1q_f32, vst1_u16};
        use std::arch::asm;
        let mut out = [0u16; 4];
        // SAFETY: a `Neon` proves the CPU has NEON (the lanes module); `f` holds the four elements loaded and `out`
        // the four stored; the instruction reads and writes registers only.
        unsafe {
            let v = vld1q_f32(f.as_ptr());
            let h: uint16x4_t;
            asm!(
                "fcvtn {h:v}.4h, {v:v}.4s",
                v = in(vreg) v,
                h = lateout(vreg) h,
                options(pure, nomem, nostack, preserves_flags)
            );
            vst1_u16(out.as_mut_ptr(), h);
        }
        out
    }

    #[cfg(miri)]
    fn widen(_: Neon, h: [u16; 4]) -> [f32; 4] {
        h.map(super::half_to_float_quiet)
    }

    #[cfg(miri)]
    fn narrow(_: Neon, f: [f32; 4]) -> [u16; 4] {
        f.map(super::float_to_half)
    }

    /// Converts `input` into `output` four at a time with `convert`, as the original's kernel walks it.
    fn walk<A: Copy + Default, B: Copy + Default>(
        input: &[A],
        output: &mut [B],
        alignment: usize,
        convert: impl Fn([A; 4]) -> [B; 4],
    ) {
        let count = input.len();
        let address = input.as_ptr() as usize;
        let pre = ((alignment - address % alignment) % alignment / size_of::<A>()).min(count);
        let partial = |input: &[A], output: &mut [B]| {
            let mut lanes = [A::default(); 4];
            lanes[..input.len()].copy_from_slice(input);
            let r = convert(lanes);
            output.copy_from_slice(&r[..input.len()]);
        };
        let mut i = 0;
        if pre > 0 {
            partial(&input[..pre], &mut output[..pre]);
            i = pre;
        }
        while i + 7 < count {
            for k in [i, i + 4] {
                let r = convert(input[k..k + 4].try_into().expect("four elements"));
                output[k..k + 4].copy_from_slice(&r);
            }
            i += 8;
        }
        if i + 3 < count {
            let r = convert(input[i..i + 4].try_into().expect("four elements"));
            output[i..i + 4].copy_from_slice(&r);
            i += 4;
        }
        if i < count {
            partial(&input[i..], &mut output[i..]);
        }
    }

    pub(super) fn halves_to_floats(t: Neon, input: &[u16], output: &mut [f32]) {
        walk(input, output, 8, |h| widen(t, h));
    }

    pub(super) fn floats_to_halves(t: Neon, input: &[f32], output: &mut [u16]) {
        walk(input, output, 16, |f| narrow(t, f));
    }
}

#[cfg(target_arch = "x86_64")]
mod f16c {
    //! `MlasCastF16ToF32KernelAvx2` and `MlasCastF32ToF16KernelAvx2`, which the original gives the CPUs with AVX2:
    //! sixteen halves or eight floats at a time, the rest with the element loop.

    use crate::platform::{FloatChoice, FloatKernel};
    use std::arch::x86_64::{
        __m128i, __m256i, _MM_FROUND_TO_NEAREST_INT, _mm_storeu_si128, _mm256_castsi256_si128,
        _mm256_cvtph_ps, _mm256_cvtps_ph, _mm256_extracti128_si256, _mm256_loadu_ps,
        _mm256_loadu_si256, _mm256_storeu_ps,
    };

    /// AVX2 with F16C: the original takes F16C for granted with AVX2; here it is also asked of the CPU.
    #[derive(Clone, Copy, Debug)]
    pub(super) struct F16c(());

    impl F16c {
        pub(super) fn new(kernel: FloatKernel) -> Option<F16c> {
            let level = matches!(kernel.choice(), FloatChoice::Fma3 | FloatChoice::Avx512F);
            (level && std::arch::is_x86_feature_detected!("f16c")).then_some(F16c(()))
        }

        pub(super) fn halves_to_floats(self, input: &[u16], output: &mut [f32]) {
            let whole = input.len() / 16 * 16;
            // SAFETY: the token proves AVX2 and F16C (its constructor asks the CPU).
            unsafe { halves_to_floats(&input[..whole], &mut output[..whole]) };
            super::halves_to_floats_loop(&input[whole..], &mut output[whole..]);
        }

        pub(super) fn floats_to_halves(self, input: &[f32], output: &mut [u16]) {
            let whole = input.len() / 8 * 8;
            // SAFETY: the token proves AVX2 and F16C (its constructor asks the CPU).
            unsafe { floats_to_halves(&input[..whole], &mut output[..whole]) };
            super::floats_to_halves_loop(&input[whole..], &mut output[whole..]);
        }
    }

    /// Whole groups of sixteen, `input` and `output` of the same length, a multiple of sixteen.
    #[target_feature(enable = "avx,avx2,f16c")]
    fn halves_to_floats(input: &[u16], output: &mut [f32]) {
        for (h, f) in input.as_chunks::<16>().0.iter().zip(output.as_chunks_mut::<16>().0) {
            // SAFETY: `h` holds the sixteen halves read and `f` the sixteen floats written; the target features are
            // enabled on this function, which only the token calls.
            unsafe {
                let v = _mm256_loadu_si256(h.as_ptr().cast::<__m256i>());
                _mm256_storeu_ps(f.as_mut_ptr(), _mm256_cvtph_ps(_mm256_castsi256_si128(v)));
                _mm256_storeu_ps(
                    f[8..].as_mut_ptr(),
                    _mm256_cvtph_ps(_mm256_extracti128_si256::<1>(v)),
                );
            }
        }
    }

    /// Whole groups of eight, `input` and `output` of the same length, a multiple of eight.
    #[target_feature(enable = "avx,avx2,f16c")]
    fn floats_to_halves(input: &[f32], output: &mut [u16]) {
        for (f, h) in input.as_chunks::<8>().0.iter().zip(output.as_chunks_mut::<8>().0) {
            // SAFETY: `f` holds the eight floats read and `h` the eight halves written; the target features are
            // enabled on this function, which only the token calls.
            unsafe {
                let v = _mm256_cvtps_ph::<_MM_FROUND_TO_NEAREST_INT>(_mm256_loadu_ps(f.as_ptr()));
                _mm_storeu_si128(h.as_mut_ptr().cast::<__m128i>(), v);
            }
        }
    }
}
