// Origin: 50c0a3791bcae04f805145d158b206d57059d643090e4e6832b1910fd76db506
//! The transpose of a matrix (`transpose.cpp`): blocks of columns at a time, and within them square blocks of rows,
//! then the rows and columns left over one element at a time, as the original walks them. The square blocks go
//! through vector registers with the original's shuffles: 4 by 4 of 32 and 16 bits and 8 by 8 of 8 bits, with SSE2's
//! unpacks on x86_64 and NEON's zips on AArch64 (the original has no AVX transpose; a CPU with AVX runs the SSE2
//! blocks, as there); other targets move the block's elements by index. The original spreads the rows over its thread
//! pool; the parallel trait of T280 spreads work in this crate.
//!
//! `unsafe` here (D-151): the block loads and stores, which read and write the bytes of the elements through a
//! pointer. An element is one of the primitive types of [`TransposeElement`], which has no padding and no invalid bit
//! pattern, so its bytes are all initialized and any bytes make a valid element; every row of a block is first taken
//! as a subslice of the block's width, which panics before any pointer is read when the slice is short. SSE2 and NEON
//! are part of their architectures.
#![allow(unsafe_code)]

mod sealed {
    pub trait Sealed {}
}

/// An element [`super::transpose`] moves: a primitive of 8, 16 or 32 bits.
pub trait TransposeElement: sealed::Sealed + Copy {}

macro_rules! elements {
    ($($t:ty),*) => {
        $(
            impl sealed::Sealed for $t {}
            impl TransposeElement for $t {}
        )*
    };
}

elements!(u8, i8, u16, i16, u32, i32, f32);

/// `output[c * m + r] = input[r * n + c]`; the caller checked that both hold `m * n` elements.
pub(super) fn transpose<T: TransposeElement>(input: &[T], output: &mut [T], m: usize, n: usize) {
    match size_of::<T>() {
        4 => walk(input, output, m, n, 4, blocks::block4x4_32),
        2 => walk(input, output, m, n, 4, blocks::block4x4_16),
        _ => walk(input, output, m, n, 8, blocks::block8x8_8),
    }
}

/// The original's walk with square blocks of side `b`, moved by `block(input, input stride, output, output stride)`.
fn walk<T: Copy>(
    input: &[T],
    output: &mut [T],
    m: usize,
    n: usize,
    b: usize,
    block: fn(&[T], usize, &mut [T], usize),
) {
    let mut col = 0;
    while n - col >= b {
        let mut row = 0;
        while m - row >= b {
            block(&input[row * n + col..], n, &mut output[col * m + row..], m);
            row += b;
        }
        for r in row..m {
            for c in col..col + b {
                output[c * m + r] = input[r * n + c];
            }
        }
        col += b;
    }
    for c in col..n {
        for r in 0..m {
            output[c * m + r] = input[r * n + c];
        }
    }
}

/// The `k`-th row of `w` elements of a block, as a pointer to its bytes; panics when the slice is short.
fn row<T>(s: &[T], stride: usize, k: usize, w: usize) -> *const u8 {
    s[k * stride..k * stride + w].as_ptr().cast()
}

/// [`row`] to write.
fn row_mut<T>(s: &mut [T], stride: usize, k: usize, w: usize) -> *mut u8 {
    s[k * stride..k * stride + w].as_mut_ptr().cast()
}

#[cfg(target_arch = "x86_64")]
mod blocks {
    //! `MlasTranspose4x4Block` and `MlasTranspose8x8Block` with SSE2. The original stores half registers with
    //! `_mm_storel_pi` and `_mm_storeh_pi`; here the low half goes with `_mm_storel_epi64` and the high half after a
    //! shift of eight bytes, the same bytes to the same places.

    use super::{row, row_mut};
    use std::arch::x86_64::{
        __m128i, _mm_loadl_epi64, _mm_loadu_si128, _mm_srli_si128, _mm_storel_epi64,
        _mm_storeu_si128, _mm_unpackhi_epi16, _mm_unpackhi_epi32, _mm_unpacklo_epi8,
        _mm_unpacklo_epi16, _mm_unpacklo_epi32,
    };

    macro_rules! sse2 {
        ($e:expr) => {
            // SAFETY: SSE2 is part of x86_64; the operation reads and writes registers only.
            unsafe { $e }
        };
    }

    fn load16<T>(s: &[T], stride: usize, k: usize) -> __m128i {
        // SAFETY: `row` checked that the row holds the sixteen bytes read (module header); SSE2 is part of x86_64.
        unsafe { _mm_loadu_si128(row(s, stride, k, 16 / size_of::<T>()).cast()) }
    }

    fn load8<T>(s: &[T], stride: usize, k: usize) -> __m128i {
        // SAFETY: `row` checked that the row holds the eight bytes read (module header); SSE2 is part of x86_64.
        unsafe { _mm_loadl_epi64(row(s, stride, k, 8 / size_of::<T>()).cast()) }
    }

    fn store16<T>(s: &mut [T], stride: usize, k: usize, v: __m128i) {
        // SAFETY: `row_mut` checked that the row holds the sixteen bytes written (module header).
        unsafe { _mm_storeu_si128(row_mut(s, stride, k, 16 / size_of::<T>()).cast(), v) }
    }

    /// The low eight bytes of `v` into row `k`, then the high eight into row `k + 1`.
    fn store_halves<T>(s: &mut [T], stride: usize, k: usize, v: __m128i) {
        let w = 8 / size_of::<T>();
        // SAFETY: `row_mut` checked that each row holds the eight bytes written (module header).
        unsafe {
            _mm_storel_epi64(row_mut(s, stride, k, w).cast(), v);
            _mm_storel_epi64(row_mut(s, stride, k + 1, w).cast(), _mm_srli_si128::<8>(v));
        }
    }

    pub(super) fn block4x4_32<T>(input: &[T], is: usize, output: &mut [T], os: usize) {
        let a: [__m128i; 4] = std::array::from_fn(|k| load16(input, is, k));
        let b0 = sse2!(_mm_unpacklo_epi32(a[0], a[2]));
        let b1 = sse2!(_mm_unpackhi_epi32(a[0], a[2]));
        let b2 = sse2!(_mm_unpacklo_epi32(a[1], a[3]));
        let b3 = sse2!(_mm_unpackhi_epi32(a[1], a[3]));
        store16(output, os, 0, sse2!(_mm_unpacklo_epi32(b0, b2)));
        store16(output, os, 1, sse2!(_mm_unpackhi_epi32(b0, b2)));
        store16(output, os, 2, sse2!(_mm_unpacklo_epi32(b1, b3)));
        store16(output, os, 3, sse2!(_mm_unpackhi_epi32(b1, b3)));
    }

    pub(super) fn block4x4_16<T>(input: &[T], is: usize, output: &mut [T], os: usize) {
        let a: [__m128i; 4] = std::array::from_fn(|k| load8(input, is, k));
        let b0 = sse2!(_mm_unpacklo_epi16(a[0], a[2]));
        let b1 = sse2!(_mm_unpacklo_epi16(a[1], a[3]));
        store_halves(output, os, 0, sse2!(_mm_unpacklo_epi16(b0, b1)));
        store_halves(output, os, 2, sse2!(_mm_unpackhi_epi16(b0, b1)));
    }

    pub(super) fn block8x8_8<T>(input: &[T], is: usize, output: &mut [T], os: usize) {
        let b: [__m128i; 4] = std::array::from_fn(|k| {
            sse2!(_mm_unpacklo_epi8(load8(input, is, 2 * k), load8(input, is, 2 * k + 1)))
        });
        let c0 = sse2!(_mm_unpacklo_epi16(b[0], b[1]));
        let c1 = sse2!(_mm_unpackhi_epi16(b[0], b[1]));
        let c2 = sse2!(_mm_unpacklo_epi16(b[2], b[3]));
        let c3 = sse2!(_mm_unpackhi_epi16(b[2], b[3]));
        store_halves(output, os, 0, sse2!(_mm_unpacklo_epi32(c0, c2)));
        store_halves(output, os, 2, sse2!(_mm_unpackhi_epi32(c0, c2)));
        store_halves(output, os, 4, sse2!(_mm_unpacklo_epi32(c1, c3)));
        store_halves(output, os, 6, sse2!(_mm_unpackhi_epi32(c1, c3)));
    }
}

#[cfg(target_arch = "aarch64")]
mod blocks {
    //! `MlasTranspose4x4Block` and `MlasTranspose8x8Block` with NEON's zips. The rows are loaded and stored as bytes,
    //! which ask no alignment of the elements, and reinterpreted for the zips.

    use super::{row, row_mut};
    use std::arch::aarch64::{
        uint8x8_t, uint8x16_t, vld1_u8, vld1q_u8, vreinterpret_u8_u16, vreinterpret_u8_u32,
        vreinterpret_u16_u8, vreinterpret_u32_u16, vreinterpretq_u8_u32, vreinterpretq_u32_u8,
        vst1_u8, vst1q_u8, vzip_u8, vzip_u16, vzip_u32, vzipq_u32,
    };

    macro_rules! neon {
        ($e:expr) => {
            // SAFETY: NEON is part of AArch64; the operation reads and writes registers only.
            unsafe { $e }
        };
    }

    fn load16<T>(s: &[T], stride: usize, k: usize) -> uint8x16_t {
        // SAFETY: `row` checked that the row holds the sixteen bytes read (module header); NEON is part of AArch64.
        unsafe { vld1q_u8(row(s, stride, k, 16 / size_of::<T>())) }
    }

    fn load8<T>(s: &[T], stride: usize, k: usize) -> uint8x8_t {
        // SAFETY: `row` checked that the row holds the eight bytes read (module header); NEON is part of AArch64.
        unsafe { vld1_u8(row(s, stride, k, 8 / size_of::<T>())) }
    }

    fn store16<T>(s: &mut [T], stride: usize, k: usize, v: uint8x16_t) {
        // SAFETY: `row_mut` checked that the row holds the sixteen bytes written (module header).
        unsafe { vst1q_u8(row_mut(s, stride, k, 16 / size_of::<T>()), v) }
    }

    fn store8<T>(s: &mut [T], stride: usize, k: usize, v: uint8x8_t) {
        // SAFETY: `row_mut` checked that the row holds the eight bytes written (module header).
        unsafe { vst1_u8(row_mut(s, stride, k, 8 / size_of::<T>()), v) }
    }

    pub(super) fn block4x4_32<T>(input: &[T], is: usize, output: &mut [T], os: usize) {
        let a: [_; 4] = std::array::from_fn(|k| neon!(vreinterpretq_u32_u8(load16(input, is, k))));
        let b0 = neon!(vzipq_u32(a[0], a[2]));
        let b1 = neon!(vzipq_u32(a[1], a[3]));
        let c0 = neon!(vzipq_u32(b0.0, b1.0));
        let c1 = neon!(vzipq_u32(b0.1, b1.1));
        for (k, v) in [c0.0, c0.1, c1.0, c1.1].into_iter().enumerate() {
            store16(output, os, k, neon!(vreinterpretq_u8_u32(v)));
        }
    }

    pub(super) fn block4x4_16<T>(input: &[T], is: usize, output: &mut [T], os: usize) {
        let a: [_; 4] = std::array::from_fn(|k| neon!(vreinterpret_u16_u8(load8(input, is, k))));
        let b0 = neon!(vzip_u16(a[0], a[2]));
        let b1 = neon!(vzip_u16(a[1], a[3]));
        let c0 = neon!(vzip_u16(b0.0, b1.0));
        let c1 = neon!(vzip_u16(b0.1, b1.1));
        for (k, v) in [c0.0, c0.1, c1.0, c1.1].into_iter().enumerate() {
            store8(output, os, k, neon!(vreinterpret_u8_u16(v)));
        }
    }

    pub(super) fn block8x8_8<T>(input: &[T], is: usize, output: &mut [T], os: usize) {
        let b: [_; 4] = std::array::from_fn(|k| {
            neon!(vzip_u8(load8(input, is, 2 * k), load8(input, is, 2 * k + 1)))
        });
        let u16s = |v| neon!(vreinterpret_u16_u8(v));
        let c0 = neon!(vzip_u16(u16s(b[0].0), u16s(b[1].0)));
        let c1 = neon!(vzip_u16(u16s(b[0].1), u16s(b[1].1)));
        let c2 = neon!(vzip_u16(u16s(b[2].0), u16s(b[3].0)));
        let c3 = neon!(vzip_u16(u16s(b[2].1), u16s(b[3].1)));
        let u32s = |v| neon!(vreinterpret_u32_u16(v));
        let d0 = neon!(vzip_u32(u32s(c0.0), u32s(c2.0)));
        let d1 = neon!(vzip_u32(u32s(c0.1), u32s(c2.1)));
        let d2 = neon!(vzip_u32(u32s(c1.0), u32s(c3.0)));
        let d3 = neon!(vzip_u32(u32s(c1.1), u32s(c3.1)));
        let rows = [d0.0, d0.1, d1.0, d1.1, d2.0, d2.1, d3.0, d3.1];
        for (k, v) in rows.into_iter().enumerate() {
            store8(output, os, k, neon!(vreinterpret_u8_u32(v)));
        }
    }
}

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
mod blocks {
    //! The blocks by index, on targets without the original's shuffles.

    fn block<T: Copy>(input: &[T], is: usize, output: &mut [T], os: usize, b: usize) {
        for c in 0..b {
            for r in 0..b {
                output[c * os + r] = input[r * is + c];
            }
        }
    }

    pub(super) fn block4x4_32<T: Copy>(input: &[T], is: usize, output: &mut [T], os: usize) {
        block(input, is, output, os, 4);
    }

    pub(super) fn block4x4_16<T: Copy>(input: &[T], is: usize, output: &mut [T], os: usize) {
        block(input, is, output, os, 4);
    }

    pub(super) fn block8x8_8<T: Copy>(input: &[T], is: usize, output: &mut [T], os: usize) {
        block(input, is, output, os, 8);
    }
}
