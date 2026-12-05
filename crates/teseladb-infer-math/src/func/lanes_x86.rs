// Origin: 24f65d23f6ab83b812049c55d19583f27c471bde077a1d66f1db42e0b5e8ab97
//! The vector operations on x86_64: SSE2 (the original's `MLAS_FLOAT32X4` wrappers), AVX (the eight lanes of its
//! softmax kernels in `SoftmaxKernelAvx.S`) and FMA3 (the eight lanes and fused products of `ErfKernelFma3.S`,
//! `LogisticKernelFma3.S`, `TanhKernelFma3.S` and `TransKernelFma3.S`). The safety argument is the one of the parent
//! module: a token exists only for a kernel the CPU has.
#![allow(unsafe_code)]

use super::{FloatChoice, FloatKernel, Lanes, LanesInt};
use std::arch::x86_64::{
    __m128, __m128i, __m256, __m256i, _CMP_GT_OQ, _mm_add_epi32, _mm_add_ps, _mm_and_ps,
    _mm_andnot_ps, _mm_castps_si128, _mm_castsi128_ps, _mm_cmpgt_ps, _mm_cvttps_epi32, _mm_div_ps,
    _mm_loadu_ps, _mm_max_epi16, _mm_max_ps, _mm_min_epi16, _mm_min_ps, _mm_mul_ps, _mm_or_ps,
    _mm_set1_epi32, _mm_set1_ps, _mm_slli_epi32, _mm_storeu_ps, _mm_sub_epi32, _mm_sub_ps,
    _mm_xor_ps, _mm256_add_epi32, _mm256_add_ps, _mm256_and_ps, _mm256_andnot_ps,
    _mm256_castps_si256, _mm256_castsi256_ps, _mm256_cmp_ps, _mm256_cvttps_epi32, _mm256_div_ps,
    _mm256_fmadd_ps, _mm256_fmsub_ps, _mm256_loadu_ps, _mm256_max_epi32, _mm256_max_ps,
    _mm256_min_epi32, _mm256_min_ps, _mm256_mul_ps, _mm256_or_ps, _mm256_set1_epi32,
    _mm256_set1_ps, _mm256_slli_epi32, _mm256_storeu_ps, _mm256_sub_epi32, _mm256_sub_ps,
    _mm256_xor_ps,
};

/// SSE2, which every x86_64 CPU has.
#[derive(Clone, Copy, Debug)]
pub(in crate::func) struct Sse2(());

/// AVX: the floating-point operations of eight lanes.
#[derive(Clone, Copy, Debug)]
pub(in crate::func) struct Avx(());

/// AVX2 with FMA: eight lanes with fused products and integer operations.
#[derive(Clone, Copy, Debug)]
pub(in crate::func) struct Fma3(());

impl Sse2 {
    pub(in crate::func) fn new(kernel: FloatKernel) -> Option<Sse2> {
        (kernel.choice() != FloatChoice::Scalar).then_some(Sse2(()))
    }
}

impl Avx {
    pub(in crate::func) fn new(kernel: FloatKernel) -> Option<Avx> {
        matches!(kernel.choice(), FloatChoice::Avx | FloatChoice::Fma3 | FloatChoice::Avx512F)
            .then_some(Avx(()))
    }
}

impl Fma3 {
    pub(in crate::func) fn new(kernel: FloatKernel) -> Option<Fma3> {
        matches!(kernel.choice(), FloatChoice::Fma3 | FloatChoice::Avx512F).then_some(Fma3(()))
    }
}

macro_rules! simd {
    ($e:expr) => {
        // SAFETY: the token proves the CPU has the instructions (parent module); the operation reads and writes
        // registers only.
        unsafe { $e }
    };
}

fn array4(v: __m128) -> [f32; 4] {
    let mut a = [0.0; 4];
    // SAFETY: `a` holds the four elements written; SSE2 is part of x86_64.
    unsafe { _mm_storeu_ps(a.as_mut_ptr(), v) };
    a
}

fn array8(store: impl FnOnce(*mut f32)) -> [f32; 8] {
    let mut a = [0.0; 8];
    store(a.as_mut_ptr());
    a
}

/// The horizontal reduction of eight lanes: the high half onto the low half, then the four lanes.
fn fold8(a: [f32; 8], f: impl Fn(f32, f32) -> f32) -> f32 {
    let h = [f(a[0], a[4]), f(a[1], a[5]), f(a[2], a[6]), f(a[3], a[7])];
    f(f(h[0], h[1]), f(h[2], h[3]))
}

fn sse_max(a: f32, b: f32) -> f32 {
    if a > b { a } else { b }
}

fn sse_min(a: f32, b: f32) -> f32 {
    if a < b { a } else { b }
}

impl Lanes for Sse2 {
    type F = __m128;
    const N: usize = 4;
    const ASSEMBLER: bool = false;

    #[inline(always)]
    fn run<R>(self, f: impl FnOnce(Self) -> R) -> R {
        f(self)
    }
    #[inline(always)]
    fn splat(self, x: f32) -> __m128 {
        simd!(_mm_set1_ps(x))
    }
    #[inline(always)]
    fn load(self, s: &[f32]) -> __m128 {
        let s = &s[..4];
        // SAFETY: `s` holds the four elements read; SSE2 is part of x86_64.
        unsafe { _mm_loadu_ps(s.as_ptr()) }
    }
    #[inline(always)]
    fn store(self, v: __m128, s: &mut [f32]) {
        let s = &mut s[..4];
        // SAFETY: `s` holds the four elements written; SSE2 is part of x86_64.
        unsafe { _mm_storeu_ps(s.as_mut_ptr(), v) }
    }
    #[inline(always)]
    fn add(self, a: __m128, b: __m128) -> __m128 {
        simd!(_mm_add_ps(a, b))
    }
    #[inline(always)]
    fn sub(self, a: __m128, b: __m128) -> __m128 {
        simd!(_mm_sub_ps(a, b))
    }
    #[inline(always)]
    fn mul(self, a: __m128, b: __m128) -> __m128 {
        simd!(_mm_mul_ps(a, b))
    }
    #[inline(always)]
    fn div(self, a: __m128, b: __m128) -> __m128 {
        simd!(_mm_div_ps(a, b))
    }
    #[inline(always)]
    fn mul_add(self, a: __m128, b: __m128, c: __m128) -> __m128 {
        simd!(_mm_add_ps(_mm_mul_ps(a, b), c))
    }
    #[inline(always)]
    fn mul_sub(self, a: __m128, b: __m128, c: __m128) -> __m128 {
        simd!(_mm_sub_ps(_mm_mul_ps(a, b), c))
    }
    #[inline(always)]
    fn max(self, a: __m128, b: __m128) -> __m128 {
        simd!(_mm_max_ps(a, b))
    }
    #[inline(always)]
    fn min(self, a: __m128, b: __m128) -> __m128 {
        simd!(_mm_min_ps(a, b))
    }
    #[inline(always)]
    fn reduce_add(self, v: __m128) -> f32 {
        let a = array4(v);
        (a[0] + a[2]) + (a[1] + a[3])
    }
    #[inline(always)]
    fn reduce_max(self, v: __m128) -> f32 {
        let a = array4(v);
        sse_max(sse_max(a[0], a[2]), sse_max(a[1], a[3]))
    }
    #[inline(always)]
    fn reduce_min(self, v: __m128) -> f32 {
        let a = array4(v);
        sse_min(sse_min(a[0], a[2]), sse_min(a[1], a[3]))
    }
    #[inline(always)]
    fn lane0(self, v: __m128) -> f32 {
        array4(v)[0]
    }
}

impl LanesInt for Sse2 {
    type I = __m128i;
    #[inline(always)]
    fn and(self, a: __m128, b: __m128) -> __m128 {
        simd!(_mm_and_ps(a, b))
    }
    #[inline(always)]
    fn and_not(self, a: __m128, b: __m128) -> __m128 {
        simd!(_mm_andnot_ps(a, b))
    }
    #[inline(always)]
    fn or(self, a: __m128, b: __m128) -> __m128 {
        simd!(_mm_or_ps(a, b))
    }
    #[inline(always)]
    fn xor(self, a: __m128, b: __m128) -> __m128 {
        simd!(_mm_xor_ps(a, b))
    }
    #[inline(always)]
    fn gt(self, a: __m128, b: __m128) -> __m128 {
        simd!(_mm_cmpgt_ps(a, b))
    }
    #[inline(always)]
    fn trunc_i(self, a: __m128) -> __m128i {
        simd!(_mm_cvttps_epi32(a))
    }
    #[inline(always)]
    fn cast_i(self, a: __m128) -> __m128i {
        simd!(_mm_castps_si128(a))
    }
    #[inline(always)]
    fn cast_f(self, i: __m128i) -> __m128 {
        simd!(_mm_castsi128_ps(i))
    }
    #[inline(always)]
    fn splat_i(self, x: i32) -> __m128i {
        simd!(_mm_set1_epi32(x))
    }
    #[inline(always)]
    fn add_i(self, a: __m128i, b: __m128i) -> __m128i {
        simd!(_mm_add_epi32(a, b))
    }
    #[inline(always)]
    fn sub_i(self, a: __m128i, b: __m128i) -> __m128i {
        simd!(_mm_sub_epi32(a, b))
    }
    // SSE2 has no 32-bit minimum or maximum; the low 16 bits of both operands are zero, so the original compares the
    // high halves as 16-bit lanes.
    #[inline(always)]
    fn min_i(self, a: __m128i, b: __m128i) -> __m128i {
        simd!(_mm_min_epi16(a, b))
    }
    #[inline(always)]
    fn max_i(self, a: __m128i, b: __m128i) -> __m128i {
        simd!(_mm_max_epi16(a, b))
    }
    #[inline(always)]
    fn shl23(self, a: __m128i) -> __m128i {
        simd!(_mm_slli_epi32::<23>(a))
    }
}

/// The floating-point operations of eight lanes, shared by AVX and FMA3 but for the products.
macro_rules! lanes8 {
    ($token:ty, $features:literal, $assembler:expr, $mul_add:ident, $mul_sub:ident) => {
        impl Lanes for $token {
            type F = __m256;
            const N: usize = 8;
            const ASSEMBLER: bool = $assembler;

            #[inline(always)]
            fn run<R>(self, f: impl FnOnce(Self) -> R) -> R {
                #[target_feature(enable = $features)]
                fn enter<R>(t: $token, f: impl FnOnce($token) -> R) -> R {
                    f(t)
                }
                // SAFETY: the token proves the CPU has these instructions (parent module).
                unsafe { enter(self, f) }
            }
            #[inline(always)]
            fn splat(self, x: f32) -> __m256 {
                simd!(_mm256_set1_ps(x))
            }
            #[inline(always)]
            fn load(self, s: &[f32]) -> __m256 {
                let s = &s[..8];
                // SAFETY: `s` holds the eight elements read; the token proves AVX.
                unsafe { _mm256_loadu_ps(s.as_ptr()) }
            }
            #[inline(always)]
            fn store(self, v: __m256, s: &mut [f32]) {
                let s = &mut s[..8];
                // SAFETY: `s` holds the eight elements written; the token proves AVX.
                unsafe { _mm256_storeu_ps(s.as_mut_ptr(), v) }
            }
            #[inline(always)]
            fn add(self, a: __m256, b: __m256) -> __m256 {
                simd!(_mm256_add_ps(a, b))
            }
            #[inline(always)]
            fn sub(self, a: __m256, b: __m256) -> __m256 {
                simd!(_mm256_sub_ps(a, b))
            }
            #[inline(always)]
            fn mul(self, a: __m256, b: __m256) -> __m256 {
                simd!(_mm256_mul_ps(a, b))
            }
            #[inline(always)]
            fn div(self, a: __m256, b: __m256) -> __m256 {
                simd!(_mm256_div_ps(a, b))
            }
            #[inline(always)]
            fn mul_add(self, a: __m256, b: __m256, c: __m256) -> __m256 {
                $mul_add(self, a, b, c)
            }
            #[inline(always)]
            fn mul_sub(self, a: __m256, b: __m256, c: __m256) -> __m256 {
                $mul_sub(self, a, b, c)
            }
            #[inline(always)]
            fn max(self, a: __m256, b: __m256) -> __m256 {
                simd!(_mm256_max_ps(a, b))
            }
            #[inline(always)]
            fn min(self, a: __m256, b: __m256) -> __m256 {
                simd!(_mm256_min_ps(a, b))
            }
            #[inline(always)]
            fn reduce_add(self, v: __m256) -> f32 {
                fold8(self.array(v), |x, y| x + y)
            }
            #[inline(always)]
            fn reduce_max(self, v: __m256) -> f32 {
                fold8(self.array(v), sse_max)
            }
            #[inline(always)]
            fn reduce_min(self, v: __m256) -> f32 {
                fold8(self.array(v), sse_min)
            }
            #[inline(always)]
            fn lane0(self, v: __m256) -> f32 {
                self.array(v)[0]
            }
        }

        impl $token {
            #[inline(always)]
            fn array(self, v: __m256) -> [f32; 8] {
                // SAFETY: `array8` hands a pointer to eight elements; the token proves AVX.
                array8(|p| unsafe { _mm256_storeu_ps(p, v) })
            }
        }
    };
}

#[inline(always)]
fn avx_mul_add(_: Avx, a: __m256, b: __m256, c: __m256) -> __m256 {
    simd!(_mm256_add_ps(_mm256_mul_ps(a, b), c))
}

#[inline(always)]
fn avx_mul_sub(_: Avx, a: __m256, b: __m256, c: __m256) -> __m256 {
    simd!(_mm256_sub_ps(_mm256_mul_ps(a, b), c))
}

#[inline(always)]
fn fma_mul_add(_: Fma3, a: __m256, b: __m256, c: __m256) -> __m256 {
    simd!(_mm256_fmadd_ps(a, b, c))
}

#[inline(always)]
fn fma_mul_sub(_: Fma3, a: __m256, b: __m256, c: __m256) -> __m256 {
    simd!(_mm256_fmsub_ps(a, b, c))
}

lanes8!(Avx, "avx", false, avx_mul_add, avx_mul_sub);
lanes8!(Fma3, "avx,avx2,fma", true, fma_mul_add, fma_mul_sub);

impl LanesInt for Fma3 {
    type I = __m256i;
    #[inline(always)]
    fn and(self, a: __m256, b: __m256) -> __m256 {
        simd!(_mm256_and_ps(a, b))
    }
    #[inline(always)]
    fn and_not(self, a: __m256, b: __m256) -> __m256 {
        simd!(_mm256_andnot_ps(a, b))
    }
    #[inline(always)]
    fn or(self, a: __m256, b: __m256) -> __m256 {
        simd!(_mm256_or_ps(a, b))
    }
    #[inline(always)]
    fn xor(self, a: __m256, b: __m256) -> __m256 {
        simd!(_mm256_xor_ps(a, b))
    }
    #[inline(always)]
    fn gt(self, a: __m256, b: __m256) -> __m256 {
        simd!(_mm256_cmp_ps::<_CMP_GT_OQ>(a, b))
    }
    #[inline(always)]
    fn trunc_i(self, a: __m256) -> __m256i {
        simd!(_mm256_cvttps_epi32(a))
    }
    #[inline(always)]
    fn cast_i(self, a: __m256) -> __m256i {
        simd!(_mm256_castps_si256(a))
    }
    #[inline(always)]
    fn cast_f(self, i: __m256i) -> __m256 {
        simd!(_mm256_castsi256_ps(i))
    }
    #[inline(always)]
    fn splat_i(self, x: i32) -> __m256i {
        simd!(_mm256_set1_epi32(x))
    }
    #[inline(always)]
    fn add_i(self, a: __m256i, b: __m256i) -> __m256i {
        simd!(_mm256_add_epi32(a, b))
    }
    #[inline(always)]
    fn sub_i(self, a: __m256i, b: __m256i) -> __m256i {
        simd!(_mm256_sub_epi32(a, b))
    }
    #[inline(always)]
    fn min_i(self, a: __m256i, b: __m256i) -> __m256i {
        simd!(_mm256_min_epi32(a, b))
    }
    #[inline(always)]
    fn max_i(self, a: __m256i, b: __m256i) -> __m256i {
        simd!(_mm256_max_epi32(a, b))
    }
    #[inline(always)]
    fn shl23(self, a: __m256i) -> __m256i {
        simd!(_mm256_slli_epi32::<23>(a))
    }
}
