// Origin: 24f65d23f6ab83b812049c55d19583f27c471bde077a1d66f1db42e0b5e8ab97
//! The vector operations the functions are written with, one implementation per instruction set: the original's
//! `MLAS_FLOAT32X4` wrappers (NEON, SSE2 and a portable form of four lanes) and the eight lanes of its AVX and FMA3
//! assembler kernels. A function is written once over [`Lanes`] and [`LanesInt`], as the original writes its kernels
//! once over its wrappers, and each instruction set gives the same rounding as the original's: the products are fused
//! into their sums with NEON and FMA3 and rounded twice with SSE2, AVX and the portable form; `max` and `min` keep the
//! instruction's NaN rule (SSE and AVX return the second operand when one is a NaN, NEON returns the NaN).
//!
//! `unsafe` here (D-151): the intrinsics, which need their instructions on the CPU and read or write through a
//! pointer. A token of an instruction set ([`Neon`], [`Sse2`], [`Avx`], [`Fma3`]) is built only from a
//! [`FloatKernel`] that the CPU has, so holding one proves the instructions are there; every load and store first
//! takes a subslice of the lane count, which panics before any pointer is read when the slice is short.
#![allow(unsafe_code)]

use crate::platform::{FloatChoice, FloatKernel};

/// The floating-point operations of one instruction set, on vectors of [`Lanes::N`] lanes.
pub(super) trait Lanes: Copy {
    /// A vector of `f32`.
    type F: Copy;
    /// The lanes of a vector.
    const N: usize;
    /// Whether this is an assembler kernel of the original (FMA3): those finish a buffer with one masked vector, not
    /// element by element, and differ in a few details named where they apply.
    const ASSEMBLER: bool;

    /// Runs `f` inside a function compiled for the instruction set, so that the operations inline into it.
    fn run<R>(self, f: impl FnOnce(Self) -> R) -> R;
    fn splat(self, x: f32) -> Self::F;
    /// The first [`Lanes::N`] elements of `s`.
    fn load(self, s: &[f32]) -> Self::F;
    /// Writes the vector over the first [`Lanes::N`] elements of `s`.
    fn store(self, v: Self::F, s: &mut [f32]);
    fn add(self, a: Self::F, b: Self::F) -> Self::F;
    fn sub(self, a: Self::F, b: Self::F) -> Self::F;
    fn mul(self, a: Self::F, b: Self::F) -> Self::F;
    fn div(self, a: Self::F, b: Self::F) -> Self::F;
    /// `a * b + c`.
    fn mul_add(self, a: Self::F, b: Self::F, c: Self::F) -> Self::F;
    /// `a * b - c`, which only the AVX2 rotary kernel uses.
    #[cfg(target_arch = "x86_64")]
    fn mul_sub(self, a: Self::F, b: Self::F, c: Self::F) -> Self::F;
    /// `c - a * b`, which only the NEON rotary kernel uses.
    #[cfg(target_arch = "aarch64")]
    fn neg_mul_add(self, a: Self::F, b: Self::F, c: Self::F) -> Self::F;
    fn max(self, a: Self::F, b: Self::F) -> Self::F;
    fn min(self, a: Self::F, b: Self::F) -> Self::F;
    fn reduce_add(self, v: Self::F) -> f32;
    fn reduce_max(self, v: Self::F) -> f32;
    fn reduce_min(self, v: Self::F) -> f32;
    fn lane0(self, v: Self::F) -> f32;
    /// `a * b + c` on one element, as the original's compiler builds it for the scalar loops: fused on aarch64,
    /// rounded twice on x86_64.
    fn scalar_mul_add(self, a: f32, b: f32, c: f32) -> f32 {
        a * b + c
    }
}

/// The bit and integer operations the exponential and the error function need.
pub(super) trait LanesInt: Lanes {
    /// A vector of `i32`.
    type I: Copy;
    fn and(self, a: Self::F, b: Self::F) -> Self::F;
    /// `!a & b`.
    fn and_not(self, a: Self::F, b: Self::F) -> Self::F;
    fn or(self, a: Self::F, b: Self::F) -> Self::F;
    fn xor(self, a: Self::F, b: Self::F) -> Self::F;
    /// All ones where `a > b`.
    fn gt(self, a: Self::F, b: Self::F) -> Self::F;
    /// Each lane converted to `i32`, truncated.
    fn trunc_i(self, a: Self::F) -> Self::I;
    fn cast_i(self, a: Self::F) -> Self::I;
    fn cast_f(self, i: Self::I) -> Self::F;
    fn splat_i(self, x: i32) -> Self::I;
    fn add_i(self, a: Self::I, b: Self::I) -> Self::I;
    fn sub_i(self, a: Self::I, b: Self::I) -> Self::I;
    /// The minimum of two exponents whose low 16 bits are zero.
    fn min_i(self, a: Self::I, b: Self::I) -> Self::I;
    /// The maximum of two exponents whose low 16 bits are zero.
    fn max_i(self, a: Self::I, b: Self::I) -> Self::I;
    /// Shifted left by 23 bits, into the exponent of an `f32`.
    fn shl23(self, a: Self::I) -> Self::I;
}

/// The portable form of four lanes, the scalar kernel of the family: the original's wrappers with plain arithmetic.
#[derive(Clone, Copy, Debug)]
pub(super) struct Portable4;

fn zip4<T: Copy, U>(a: [T; 4], b: [T; 4], f: impl Fn(T, T) -> U) -> [U; 4] {
    [f(a[0], b[0]), f(a[1], b[1]), f(a[2], b[2]), f(a[3], b[3])]
}

/// SSE's `max`: the second operand unless the first is greater.
fn sse_max(a: f32, b: f32) -> f32 {
    if a > b { a } else { b }
}

/// SSE's `min`: the second operand unless the first is smaller.
fn sse_min(a: f32, b: f32) -> f32 {
    if a < b { a } else { b }
}

/// The original's horizontal sum of four lanes on x86: `(v0 + v2) + (v1 + v3)`.
fn sum4(v: [f32; 4]) -> f32 {
    (v[0] + v[2]) + (v[1] + v[3])
}

fn fold4(v: [f32; 4], f: impl Fn(f32, f32) -> f32) -> f32 {
    f(f(v[0], v[2]), f(v[1], v[3]))
}

impl Lanes for Portable4 {
    type F = [f32; 4];
    const N: usize = 4;
    const ASSEMBLER: bool = false;

    fn run<R>(self, f: impl FnOnce(Self) -> R) -> R {
        f(self)
    }
    fn splat(self, x: f32) -> [f32; 4] {
        [x; 4]
    }
    fn load(self, s: &[f32]) -> [f32; 4] {
        [s[0], s[1], s[2], s[3]]
    }
    fn store(self, v: [f32; 4], s: &mut [f32]) {
        s[..4].copy_from_slice(&v);
    }
    fn add(self, a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
        zip4(a, b, |x, y| x + y)
    }
    fn sub(self, a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
        zip4(a, b, |x, y| x - y)
    }
    fn mul(self, a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
        zip4(a, b, |x, y| x * y)
    }
    fn div(self, a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
        zip4(a, b, |x, y| x / y)
    }
    fn mul_add(self, a: [f32; 4], b: [f32; 4], c: [f32; 4]) -> [f32; 4] {
        self.add(self.mul(a, b), c)
    }
    #[cfg(target_arch = "x86_64")]
    fn mul_sub(self, a: [f32; 4], b: [f32; 4], c: [f32; 4]) -> [f32; 4] {
        self.sub(self.mul(a, b), c)
    }
    #[cfg(target_arch = "aarch64")]
    fn neg_mul_add(self, a: [f32; 4], b: [f32; 4], c: [f32; 4]) -> [f32; 4] {
        self.sub(c, self.mul(a, b))
    }
    fn max(self, a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
        zip4(a, b, sse_max)
    }
    fn min(self, a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
        zip4(a, b, sse_min)
    }
    fn reduce_add(self, v: [f32; 4]) -> f32 {
        sum4(v)
    }
    fn reduce_max(self, v: [f32; 4]) -> f32 {
        fold4(v, sse_max)
    }
    fn reduce_min(self, v: [f32; 4]) -> f32 {
        fold4(v, sse_min)
    }
    fn lane0(self, v: [f32; 4]) -> f32 {
        v[0]
    }
}

impl LanesInt for Portable4 {
    type I = [i32; 4];
    fn and(self, a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
        zip4(a, b, |x, y| f32::from_bits(x.to_bits() & y.to_bits()))
    }
    fn and_not(self, a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
        zip4(a, b, |x, y| f32::from_bits(!x.to_bits() & y.to_bits()))
    }
    fn or(self, a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
        zip4(a, b, |x, y| f32::from_bits(x.to_bits() | y.to_bits()))
    }
    fn xor(self, a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
        zip4(a, b, |x, y| f32::from_bits(x.to_bits() ^ y.to_bits()))
    }
    fn gt(self, a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
        zip4(a, b, |x, y| f32::from_bits(if x > y { u32::MAX } else { 0 }))
    }
    fn trunc_i(self, a: [f32; 4]) -> [i32; 4] {
        // The SSE2 conversion: out of range or NaN gives i32::MIN.
        a.map(|x| {
            if x.is_nan() || x >= 2_147_483_648.0 || x < -2_147_483_648.0 {
                i32::MIN
            } else {
                x as i32
            }
        })
    }
    fn cast_i(self, a: [f32; 4]) -> [i32; 4] {
        a.map(|x| x.to_bits() as i32)
    }
    fn cast_f(self, i: [i32; 4]) -> [f32; 4] {
        i.map(|x| f32::from_bits(x as u32))
    }
    fn splat_i(self, x: i32) -> [i32; 4] {
        [x; 4]
    }
    fn add_i(self, a: [i32; 4], b: [i32; 4]) -> [i32; 4] {
        zip4(a, b, i32::wrapping_add)
    }
    fn sub_i(self, a: [i32; 4], b: [i32; 4]) -> [i32; 4] {
        zip4(a, b, i32::wrapping_sub)
    }
    fn min_i(self, a: [i32; 4], b: [i32; 4]) -> [i32; 4] {
        zip4(a, b, i32::min)
    }
    fn max_i(self, a: [i32; 4], b: [i32; 4]) -> [i32; 4] {
        zip4(a, b, i32::max)
    }
    fn shl23(self, a: [i32; 4]) -> [i32; 4] {
        a.map(|x| x.wrapping_shl(23))
    }
}

#[cfg(target_arch = "aarch64")]
pub(super) use neon::Neon;

#[cfg(target_arch = "aarch64")]
mod neon {
    use super::{FloatChoice, FloatKernel, Lanes, LanesInt};
    use std::arch::aarch64::{
        float32x4_t, int32x4_t, vaddq_f32, vaddq_s32, vandq_u32, vbicq_u32, vcgtq_f32, vdivq_f32,
        vdupq_n_f32, vdupq_n_s32, veorq_u32, vfmaq_f32, vfmsq_f32, vgetq_lane_f32, vld1q_f32,
        vmaxq_s32, vminq_s32, vmulq_f32, vorrq_u32, vreinterpretq_f32_s32, vreinterpretq_f32_u32,
        vreinterpretq_s32_f32, vreinterpretq_u32_f32, vshlq_n_s32, vst1q_f32, vsubq_f32, vsubq_s32,
    };
    #[cfg(not(miri))]
    use std::arch::aarch64::{
        vaddvq_f32, vcvtq_s32_f32, vmaxq_f32, vmaxvq_f32, vminq_f32, vminvq_f32,
    };

    /// NEON, which every aarch64 CPU has.
    #[derive(Clone, Copy, Debug)]
    pub(in crate::func) struct Neon(());

    impl Neon {
        pub(in crate::func) fn new(kernel: FloatKernel) -> Option<Neon> {
            (kernel.choice() == FloatChoice::Neon).then_some(Neon(()))
        }
    }

    // Miri does not interpret NEON's FMAX and FMIN (nor their reductions), the sum across a vector or the conversion
    // to integers; under Miri the same results come from the lanes one by one with the instructions' rules: for
    // FMAX and FMIN a NaN wins, and +0 is the maximum and -0 the minimum of the two zeros; FADDV adds the lanes in
    // pairs.

    #[cfg(miri)]
    fn fmax(a: f32, b: f32) -> f32 {
        if a.is_nan() || b.is_nan() {
            return if a.is_nan() { a } else { b };
        }
        if a == b { f32::from_bits(a.to_bits() & b.to_bits()) } else { a.max(b) }
    }

    #[cfg(miri)]
    fn fmin(a: f32, b: f32) -> f32 {
        if a.is_nan() || b.is_nan() {
            return if a.is_nan() { a } else { b };
        }
        if a == b { f32::from_bits(a.to_bits() | b.to_bits()) } else { a.min(b) }
    }

    #[cfg(miri)]
    impl Neon {
        fn array(self, v: float32x4_t) -> [f32; 4] {
            let mut a = [0.0f32; 4];
            self.store(v, &mut a);
            a
        }

        fn lanewise(self, a: float32x4_t, b: float32x4_t, f: fn(f32, f32) -> f32) -> float32x4_t {
            let (a, b) = (self.array(a), self.array(b));
            self.load(&[f(a[0], b[0]), f(a[1], b[1]), f(a[2], b[2]), f(a[3], b[3])])
        }

        fn fold(self, v: float32x4_t, f: fn(f32, f32) -> f32) -> f32 {
            let a = self.array(v);
            f(f(a[0], a[1]), f(a[2], a[3]))
        }
    }

    macro_rules! neon {
        ($e:expr) => {
            // SAFETY: a `Neon` exists only when the CPU has NEON (module header); the operation reads and writes
            // registers only.
            unsafe { $e }
        };
    }

    impl Lanes for Neon {
        type F = float32x4_t;
        const N: usize = 4;
        const ASSEMBLER: bool = false;

        #[inline(always)]
        fn run<R>(self, f: impl FnOnce(Self) -> R) -> R {
            f(self)
        }
        #[inline(always)]
        fn splat(self, x: f32) -> float32x4_t {
            neon!(vdupq_n_f32(x))
        }
        #[inline(always)]
        fn load(self, s: &[f32]) -> float32x4_t {
            let s = &s[..4];
            // SAFETY: `s` holds the four elements read (the subslice above panics otherwise); NEON is present.
            unsafe { vld1q_f32(s.as_ptr()) }
        }
        #[inline(always)]
        fn store(self, v: float32x4_t, s: &mut [f32]) {
            let s = &mut s[..4];
            // SAFETY: `s` holds the four elements written (the subslice above panics otherwise); NEON is present.
            unsafe { vst1q_f32(s.as_mut_ptr(), v) }
        }
        #[inline(always)]
        fn add(self, a: float32x4_t, b: float32x4_t) -> float32x4_t {
            neon!(vaddq_f32(a, b))
        }
        #[inline(always)]
        fn sub(self, a: float32x4_t, b: float32x4_t) -> float32x4_t {
            neon!(vsubq_f32(a, b))
        }
        #[inline(always)]
        fn mul(self, a: float32x4_t, b: float32x4_t) -> float32x4_t {
            neon!(vmulq_f32(a, b))
        }
        #[inline(always)]
        fn div(self, a: float32x4_t, b: float32x4_t) -> float32x4_t {
            neon!(vdivq_f32(a, b))
        }
        #[inline(always)]
        fn mul_add(self, a: float32x4_t, b: float32x4_t, c: float32x4_t) -> float32x4_t {
            neon!(vfmaq_f32(c, a, b))
        }
        #[inline(always)]
        fn neg_mul_add(self, a: float32x4_t, b: float32x4_t, c: float32x4_t) -> float32x4_t {
            neon!(vfmsq_f32(c, a, b))
        }
        #[inline(always)]
        fn max(self, a: float32x4_t, b: float32x4_t) -> float32x4_t {
            #[cfg(not(miri))]
            return neon!(vmaxq_f32(a, b));
            #[cfg(miri)]
            return self.lanewise(a, b, fmax);
        }
        #[inline(always)]
        fn min(self, a: float32x4_t, b: float32x4_t) -> float32x4_t {
            #[cfg(not(miri))]
            return neon!(vminq_f32(a, b));
            #[cfg(miri)]
            return self.lanewise(a, b, fmin);
        }
        #[inline(always)]
        fn reduce_add(self, v: float32x4_t) -> f32 {
            #[cfg(not(miri))]
            return neon!(vaddvq_f32(v));
            #[cfg(miri)]
            return self.fold(v, |x, y| x + y);
        }
        #[inline(always)]
        fn reduce_max(self, v: float32x4_t) -> f32 {
            #[cfg(not(miri))]
            return neon!(vmaxvq_f32(v));
            #[cfg(miri)]
            return self.fold(v, fmax);
        }
        #[inline(always)]
        fn reduce_min(self, v: float32x4_t) -> f32 {
            #[cfg(not(miri))]
            return neon!(vminvq_f32(v));
            #[cfg(miri)]
            return self.fold(v, fmin);
        }
        #[inline(always)]
        fn lane0(self, v: float32x4_t) -> f32 {
            neon!(vgetq_lane_f32::<0>(v))
        }
        #[inline(always)]
        fn scalar_mul_add(self, a: f32, b: f32, c: f32) -> f32 {
            a.mul_add(b, c)
        }
    }

    impl LanesInt for Neon {
        type I = int32x4_t;
        #[inline(always)]
        fn and(self, a: float32x4_t, b: float32x4_t) -> float32x4_t {
            neon!(vreinterpretq_f32_u32(vandq_u32(
                vreinterpretq_u32_f32(a),
                vreinterpretq_u32_f32(b)
            )))
        }
        #[inline(always)]
        fn and_not(self, a: float32x4_t, b: float32x4_t) -> float32x4_t {
            neon!(vreinterpretq_f32_u32(vbicq_u32(
                vreinterpretq_u32_f32(b),
                vreinterpretq_u32_f32(a)
            )))
        }
        #[inline(always)]
        fn or(self, a: float32x4_t, b: float32x4_t) -> float32x4_t {
            neon!(vreinterpretq_f32_u32(vorrq_u32(
                vreinterpretq_u32_f32(a),
                vreinterpretq_u32_f32(b)
            )))
        }
        #[inline(always)]
        fn xor(self, a: float32x4_t, b: float32x4_t) -> float32x4_t {
            neon!(vreinterpretq_f32_u32(veorq_u32(
                vreinterpretq_u32_f32(a),
                vreinterpretq_u32_f32(b)
            )))
        }
        #[inline(always)]
        fn gt(self, a: float32x4_t, b: float32x4_t) -> float32x4_t {
            neon!(vreinterpretq_f32_u32(vcgtq_f32(a, b)))
        }
        #[inline(always)]
        fn trunc_i(self, a: float32x4_t) -> int32x4_t {
            #[cfg(not(miri))]
            return neon!(vcvtq_s32_f32(a));
            // FCVTZS saturates and turns NaN into 0, as `as` does.
            #[cfg(miri)]
            return {
                let a = self.array(a);
                let i = [a[0] as i32, a[1] as i32, a[2] as i32, a[3] as i32];
                // SAFETY: `i` holds the four elements read; NEON is present.
                unsafe { std::arch::aarch64::vld1q_s32(i.as_ptr()) }
            };
        }
        #[inline(always)]
        fn cast_i(self, a: float32x4_t) -> int32x4_t {
            neon!(vreinterpretq_s32_f32(a))
        }
        #[inline(always)]
        fn cast_f(self, i: int32x4_t) -> float32x4_t {
            neon!(vreinterpretq_f32_s32(i))
        }
        #[inline(always)]
        fn splat_i(self, x: i32) -> int32x4_t {
            neon!(vdupq_n_s32(x))
        }
        #[inline(always)]
        fn add_i(self, a: int32x4_t, b: int32x4_t) -> int32x4_t {
            neon!(vaddq_s32(a, b))
        }
        #[inline(always)]
        fn sub_i(self, a: int32x4_t, b: int32x4_t) -> int32x4_t {
            neon!(vsubq_s32(a, b))
        }
        #[inline(always)]
        fn min_i(self, a: int32x4_t, b: int32x4_t) -> int32x4_t {
            neon!(vminq_s32(a, b))
        }
        #[inline(always)]
        fn max_i(self, a: int32x4_t, b: int32x4_t) -> int32x4_t {
            neon!(vmaxq_s32(a, b))
        }
        #[inline(always)]
        fn shl23(self, a: int32x4_t) -> int32x4_t {
            neon!(vshlq_n_s32::<23>(a))
        }
    }
}

#[cfg(target_arch = "x86_64")]
pub(super) use x86::{Avx, Fma3, Sse2};

#[cfg(target_arch = "x86_64")]
#[path = "lanes_x86.rs"]
mod x86;
