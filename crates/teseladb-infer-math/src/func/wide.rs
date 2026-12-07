// Origin: 24f65d23f6ab83b812049c55d19583f27c471bde077a1d66f1db42e0b5e8ab97
//! The vector operations of sixteen lanes the AVX-512F kernels are written with ([`Wide`]), on the AVX-512F
//! instructions ([`Avx512F`]) and, for the tests, element by element with the same rules ([`Emulated16`]), so that the
//! kernels run on any CPU and the instructions' version is checked against them where the CPU has them.
//!
//! The rules are the instructions': `max` and `min` return the second operand unless the first is greater (smaller),
//! which also decides NaN and the two zeros; the products are fused; `scalef` is `a * 2^floor(b)` rounded once.
//!
//! `unsafe` here (D-151): the intrinsics, which need AVX-512F on the CPU and read or write through a pointer. An
//! [`Avx512F`] is built only from a [`FloatKernel`] that the CPU has (its detection asks the CPU and the operating
//! system), so holding one proves the instructions are there; every load and store checks the slice's length first.
#![allow(unsafe_code)]

/// The lanes of a vector.
pub(super) const LANES: usize = 16;

/// The floating-point operations of sixteen lanes, and their masks of one bit per lane.
pub(super) trait Wide: Copy {
    /// A vector of `f32`.
    type F: Copy;

    /// Runs `f` inside a function compiled for the instruction set, so that the operations inline into it.
    fn run<R>(self, f: impl FnOnce(Self) -> R) -> R;
    fn splat(self, x: f32) -> Self::F;
    /// The first sixteen elements of `s`.
    fn load(self, s: &[f32]) -> Self::F;
    /// The elements of `s`, fewer than sixteen, and zeros in the other lanes (a masked load).
    fn load_first(self, s: &[f32]) -> Self::F;
    /// Writes the vector over the first sixteen elements of `s`.
    fn store(self, v: Self::F, s: &mut [f32]);
    /// Writes the first `s.len()` lanes, fewer than sixteen, over `s` (a masked store).
    fn store_first(self, v: Self::F, s: &mut [f32]);
    fn to_array(self, v: Self::F) -> [f32; LANES];
    fn add(self, a: Self::F, b: Self::F) -> Self::F;
    /// `acc + v` in the first `n` lanes, `acc` in the others.
    fn add_first(self, acc: Self::F, v: Self::F, n: usize) -> Self::F;
    fn sub(self, a: Self::F, b: Self::F) -> Self::F;
    fn mul(self, a: Self::F, b: Self::F) -> Self::F;
    fn div(self, a: Self::F, b: Self::F) -> Self::F;
    /// `a * b + c`, rounded once.
    fn mul_add(self, a: Self::F, b: Self::F, c: Self::F) -> Self::F;
    fn max(self, a: Self::F, b: Self::F) -> Self::F;
    fn min(self, a: Self::F, b: Self::F) -> Self::F;
    /// `a * 2^floor(b)`, rounded once.
    fn scalef(self, a: Self::F, b: Self::F) -> Self::F;
    fn and(self, a: Self::F, b: Self::F) -> Self::F;
    /// `!a & b`.
    fn and_not(self, a: Self::F, b: Self::F) -> Self::F;
    fn or(self, a: Self::F, b: Self::F) -> Self::F;
    fn xor(self, a: Self::F, b: Self::F) -> Self::F;
    /// One bit per lane where `a > b`, false when either is a NaN.
    fn gt(self, a: Self::F, b: Self::F) -> u16;
    /// One bit per lane where `a` or `b` is a NaN.
    fn unordered(self, a: Self::F, b: Self::F) -> u16;
    /// `b` where the mask's bit is set, `a` elsewhere.
    fn blend(self, mask: u16, a: Self::F, b: Self::F) -> Self::F;
}

/// The instructions' `max` of two elements: the second unless the first is greater.
pub(super) fn x86_max(a: f32, b: f32) -> f32 {
    if a > b { a } else { b }
}

#[cfg(test)]
pub(super) use emulated::Emulated16;

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod emulated {
    use super::{LANES, Wide, x86_max};

    /// The instructions' `min` of two elements: the second unless the first is smaller.
    fn x86_min(a: f32, b: f32) -> f32 {
        if a < b { a } else { b }
    }

    /// The sixteen lanes element by element, with the instructions' rules: the model the tests run the AVX-512F
    /// kernels on, on any CPU.
    #[derive(Clone, Copy, Debug)]
    pub(in crate::func) struct Emulated16;

    type V = [f32; LANES];

    fn zip(a: V, b: V, f: impl Fn(f32, f32) -> f32) -> V {
        std::array::from_fn(|i| f(a[i], b[i]))
    }

    fn bits(a: V, b: V, f: impl Fn(u32, u32) -> u32) -> V {
        zip(a, b, |x, y| f32::from_bits(f(x.to_bits(), y.to_bits())))
    }

    fn mask(a: V, b: V, f: impl Fn(f32, f32) -> bool) -> u16 {
        (0..LANES).filter(|&i| f(a[i], b[i])).fold(0, |m, i| m | (1 << i))
    }

    /// `a * 2^floor(b)` rounded once, with the instruction's rules for NaN and the infinities.
    fn scalef(a: f32, b: f32) -> f32 {
        if a.is_nan() || b.is_nan() {
            return f32::NAN;
        }
        if b == f32::INFINITY {
            return if a == 0.0 { f32::NAN } else { a * f32::INFINITY };
        }
        if b == f32::NEG_INFINITY {
            return if a.is_infinite() { f32::NAN } else { a * 0.0 };
        }
        // Past 400 the result is an infinity or a zero whatever `a`; within it the product is exact in `f64`, so the
        // one rounding is that to `f32`.
        let k = b.floor().clamp(-400.0, 400.0) as i32;
        (f64::from(a) * 2f64.powi(k)) as f32
    }

    impl Wide for Emulated16 {
        type F = V;

        fn run<R>(self, f: impl FnOnce(Self) -> R) -> R {
            f(self)
        }
        fn splat(self, x: f32) -> V {
            [x; LANES]
        }
        fn load(self, s: &[f32]) -> V {
            std::array::from_fn(|i| s[..LANES][i])
        }
        fn load_first(self, s: &[f32]) -> V {
            assert!(s.len() < LANES);
            std::array::from_fn(|i| s.get(i).copied().unwrap_or(0.0))
        }
        fn store(self, v: V, s: &mut [f32]) {
            s[..LANES].copy_from_slice(&v);
        }
        fn store_first(self, v: V, s: &mut [f32]) {
            assert!(s.len() < LANES);
            let n = s.len();
            s.copy_from_slice(&v[..n]);
        }
        fn to_array(self, v: V) -> V {
            v
        }
        fn add(self, a: V, b: V) -> V {
            zip(a, b, |x, y| x + y)
        }
        fn add_first(self, acc: V, v: V, n: usize) -> V {
            std::array::from_fn(|i| if i < n { acc[i] + v[i] } else { acc[i] })
        }
        fn sub(self, a: V, b: V) -> V {
            zip(a, b, |x, y| x - y)
        }
        fn mul(self, a: V, b: V) -> V {
            zip(a, b, |x, y| x * y)
        }
        fn div(self, a: V, b: V) -> V {
            zip(a, b, |x, y| x / y)
        }
        fn mul_add(self, a: V, b: V, c: V) -> V {
            std::array::from_fn(|i| a[i].mul_add(b[i], c[i]))
        }
        fn max(self, a: V, b: V) -> V {
            zip(a, b, x86_max)
        }
        fn min(self, a: V, b: V) -> V {
            zip(a, b, x86_min)
        }
        fn scalef(self, a: V, b: V) -> V {
            zip(a, b, scalef)
        }
        fn and(self, a: V, b: V) -> V {
            bits(a, b, |x, y| x & y)
        }
        fn and_not(self, a: V, b: V) -> V {
            bits(a, b, |x, y| !x & y)
        }
        fn or(self, a: V, b: V) -> V {
            bits(a, b, |x, y| x | y)
        }
        fn xor(self, a: V, b: V) -> V {
            bits(a, b, |x, y| x ^ y)
        }
        fn gt(self, a: V, b: V) -> u16 {
            mask(a, b, |x, y| x > y)
        }
        fn unordered(self, a: V, b: V) -> u16 {
            mask(a, b, |x, y| x.is_nan() || y.is_nan())
        }
        fn blend(self, m: u16, a: V, b: V) -> V {
            std::array::from_fn(|i| if m & (1 << i) != 0 { b[i] } else { a[i] })
        }
    }
}

#[cfg(target_arch = "x86_64")]
pub(super) use x86::Avx512F;

#[cfg(target_arch = "x86_64")]
mod x86 {
    use super::{LANES, Wide};
    use crate::platform::{FloatChoice, FloatKernel};

    /// The mask of the first `n` lanes, `n` below sixteen.
    fn first_lanes(n: usize) -> u16 {
        debug_assert!(n < LANES);
        ((1u32 << n) - 1) as u16
    }
    use std::arch::x86_64::{
        __m512, _CMP_GT_OQ, _CMP_UNORD_Q, _mm512_add_ps, _mm512_and_si512, _mm512_andnot_si512,
        _mm512_castps_si512, _mm512_castsi512_ps, _mm512_cmp_ps_mask, _mm512_div_ps,
        _mm512_fmadd_ps, _mm512_loadu_ps, _mm512_mask_add_ps, _mm512_mask_blend_ps,
        _mm512_mask_storeu_ps, _mm512_maskz_loadu_ps, _mm512_max_ps, _mm512_min_ps, _mm512_mul_ps,
        _mm512_or_si512, _mm512_scalef_ps, _mm512_set1_ps, _mm512_storeu_ps, _mm512_sub_ps,
        _mm512_xor_si512,
    };

    /// AVX-512F, with the state of its registers saved by the operating system.
    #[derive(Clone, Copy, Debug)]
    pub(in crate::func) struct Avx512F(());

    impl Avx512F {
        pub(in crate::func) fn new(kernel: FloatKernel) -> Option<Avx512F> {
            (kernel.choice() == FloatChoice::Avx512F).then_some(Avx512F(()))
        }
    }

    macro_rules! simd {
        ($e:expr) => {
            // SAFETY: an `Avx512F` exists only when the CPU has AVX-512F (module header); the operation reads and
            // writes registers only.
            unsafe { $e }
        };
    }

    macro_rules! bitwise {
        ($op:ident, $a:expr, $b:expr) => {
            simd!(_mm512_castsi512_ps($op(_mm512_castps_si512($a), _mm512_castps_si512($b))))
        };
    }

    impl Wide for Avx512F {
        type F = __m512;

        #[inline(always)]
        fn run<R>(self, f: impl FnOnce(Self) -> R) -> R {
            #[target_feature(enable = "avx512f")]
            fn enter<R>(t: Avx512F, f: impl FnOnce(Avx512F) -> R) -> R {
                f(t)
            }
            // SAFETY: the token proves the CPU has AVX-512F (module header).
            unsafe { enter(self, f) }
        }
        #[inline(always)]
        fn splat(self, x: f32) -> __m512 {
            simd!(_mm512_set1_ps(x))
        }
        #[inline(always)]
        fn load(self, s: &[f32]) -> __m512 {
            let s = &s[..LANES];
            // SAFETY: `s` holds the sixteen elements read; the token proves AVX-512F.
            unsafe { _mm512_loadu_ps(s.as_ptr()) }
        }
        #[inline(always)]
        fn load_first(self, s: &[f32]) -> __m512 {
            assert!(s.len() < LANES);
            // SAFETY: the mask enables the `s.len()` lanes `s` holds and the instruction reads no other element; the
            // token proves AVX-512F.
            unsafe { _mm512_maskz_loadu_ps(first_lanes(s.len()), s.as_ptr()) }
        }
        #[inline(always)]
        fn store(self, v: __m512, s: &mut [f32]) {
            let s = &mut s[..LANES];
            // SAFETY: `s` holds the sixteen elements written; the token proves AVX-512F.
            unsafe { _mm512_storeu_ps(s.as_mut_ptr(), v) }
        }
        #[inline(always)]
        fn store_first(self, v: __m512, s: &mut [f32]) {
            assert!(s.len() < LANES);
            // SAFETY: the mask enables the `s.len()` lanes `s` holds and the instruction writes no other element; the
            // token proves AVX-512F.
            unsafe { _mm512_mask_storeu_ps(s.as_mut_ptr(), first_lanes(s.len()), v) }
        }
        #[inline(always)]
        fn to_array(self, v: __m512) -> [f32; LANES] {
            let mut a = [0.0; LANES];
            self.store(v, &mut a);
            a
        }
        #[inline(always)]
        fn add(self, a: __m512, b: __m512) -> __m512 {
            simd!(_mm512_add_ps(a, b))
        }
        #[inline(always)]
        fn add_first(self, acc: __m512, v: __m512, n: usize) -> __m512 {
            simd!(_mm512_mask_add_ps(acc, first_lanes(n), acc, v))
        }
        #[inline(always)]
        fn sub(self, a: __m512, b: __m512) -> __m512 {
            simd!(_mm512_sub_ps(a, b))
        }
        #[inline(always)]
        fn mul(self, a: __m512, b: __m512) -> __m512 {
            simd!(_mm512_mul_ps(a, b))
        }
        #[inline(always)]
        fn div(self, a: __m512, b: __m512) -> __m512 {
            simd!(_mm512_div_ps(a, b))
        }
        #[inline(always)]
        fn mul_add(self, a: __m512, b: __m512, c: __m512) -> __m512 {
            simd!(_mm512_fmadd_ps(a, b, c))
        }
        #[inline(always)]
        fn max(self, a: __m512, b: __m512) -> __m512 {
            simd!(_mm512_max_ps(a, b))
        }
        #[inline(always)]
        fn min(self, a: __m512, b: __m512) -> __m512 {
            simd!(_mm512_min_ps(a, b))
        }
        #[inline(always)]
        fn scalef(self, a: __m512, b: __m512) -> __m512 {
            simd!(_mm512_scalef_ps(a, b))
        }
        #[inline(always)]
        fn and(self, a: __m512, b: __m512) -> __m512 {
            bitwise!(_mm512_and_si512, a, b)
        }
        #[inline(always)]
        fn and_not(self, a: __m512, b: __m512) -> __m512 {
            bitwise!(_mm512_andnot_si512, a, b)
        }
        #[inline(always)]
        fn or(self, a: __m512, b: __m512) -> __m512 {
            bitwise!(_mm512_or_si512, a, b)
        }
        #[inline(always)]
        fn xor(self, a: __m512, b: __m512) -> __m512 {
            bitwise!(_mm512_xor_si512, a, b)
        }
        #[inline(always)]
        fn gt(self, a: __m512, b: __m512) -> u16 {
            simd!(_mm512_cmp_ps_mask::<_CMP_GT_OQ>(a, b))
        }
        #[inline(always)]
        fn unordered(self, a: __m512, b: __m512) -> u16 {
            simd!(_mm512_cmp_ps_mask::<_CMP_UNORD_Q>(a, b))
        }
        #[inline(always)]
        fn blend(self, m: u16, a: __m512, b: __m512) -> __m512 {
            simd!(_mm512_mask_blend_ps(m, a, b))
        }
    }
}
