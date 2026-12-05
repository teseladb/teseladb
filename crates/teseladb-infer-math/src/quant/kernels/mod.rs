// Origin: 421ad8f81f5da93c2988c9c14df9f0728e83a5b120b4e951c9899981ea980fa5
// Origin: d258da00a56d6d1d9b304b0acd5db4d0707b9547968bd0c4cfcc690d2bdf737e
// Origin: 16fc4c55f77c897c3709cba193708e028c03e1c0085627e3f7ffe46dd3e295cc
//! The kernels of the quantization of buffers and their dispatch. The routines of [`super`] check every length
//! before they call here. NEON on aarch64 and SSE2 on x86_64 are part of every CPU of the architecture; the AVX2 and
//! AVX-512F kernels run only on the paths of a [`crate::platform::FloatKernel`] that exists, which is when the CPU
//! has their instructions.
#![allow(unsafe_code)]

use super::{
    DepthwiseParams, Path, QLinearParams, QuantByte, QuantInt, RowRequant, add_op, binary_raw,
    depthwise_scalar, dequantize_scalar, mul_op, quantize_int4_scalar, quantize_scalar,
    requantize_row_scalar, sum_images_scalar, sum_rows_scalar,
};

#[cfg(target_arch = "aarch64")]
mod neon;
#[cfg(target_arch = "aarch64")]
use neon as simd;
#[cfg(target_arch = "x86_64")]
mod x86;
#[cfg(target_arch = "x86_64")]
use x86 as simd;

/// The bytes of a slice of `u8` or `i8`.
fn bytes<T: QuantByte>(s: &[T]) -> &[u8] {
    // SAFETY: `T` is `u8` or `i8` (the trait is sealed): one byte, alignment one, every bit pattern valid either way.
    unsafe { std::slice::from_raw_parts(s.as_ptr().cast::<u8>(), s.len()) }
}

/// The bytes of a mutable slice of `u8` or `i8`.
fn bytes_mut<T: QuantByte>(s: &mut [T]) -> &mut [u8] {
    // SAFETY: as in `bytes`; the view borrows the slice mutably for its life.
    unsafe { std::slice::from_raw_parts_mut(s.as_mut_ptr().cast::<u8>(), s.len()) }
}

/// The bytes of a slice of any quantized type, in memory order.
fn raw_bytes_mut<T: QuantInt>(s: &mut [T]) -> &mut [u8] {
    // SAFETY: `T` is `u8`, `i8`, `u16` or `i16` (the trait is sealed): plain integers without padding, which any
    // bytes form; the view covers the slice's own bytes and borrows it mutably for its life.
    unsafe { std::slice::from_raw_parts_mut(s.as_mut_ptr().cast::<u8>(), std::mem::size_of_val(s)) }
}

pub(super) fn quantize<T: QuantInt>(
    path: Path,
    input: &[f32],
    output: &mut [T],
    scale: f32,
    zero_point: T,
) {
    let zp = zero_point.to_i32();
    let (lo, hi) = ((T::MIN - zp) as f32, (T::MAX - zp) as f32);
    let out = raw_bytes_mut(output);
    let done = match path {
        Path::Scalar => 0,
        #[cfg(target_arch = "x86_64")]
        Path::Avx512F if matches!(super::kind::<T>(), super::Kind::U8 | super::Kind::I8) => {
            // SAFETY: the path exists only on a CPU with AVX-512F.
            unsafe { x86::quantize_avx512f(input, out, scale, lo, hi, zp) }
        }
        #[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
        // SAFETY: the base vector instructions are part of every CPU of the architecture.
        _ => unsafe { simd::quantize(input, out, super::kind::<T>(), scale, lo, hi, zp) },
    };
    quantize_scalar(&input[done..], &mut output[done..], scale, zero_point);
}

pub(super) fn quantize_int4(
    path: Path,
    signed: bool,
    input: &[f32],
    output: &mut [u8],
    scale: f32,
    zero_point: i8,
) {
    let (min, max) = super::int4_range(signed);
    let zp = i32::from(zero_point);
    let (lo, hi) = ((min - zp) as f32, (max - zp) as f32);
    let done = match path {
        Path::Scalar => 0,
        #[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
        // SAFETY: the base vector instructions are part of every CPU of the architecture.
        _ => unsafe { simd::quantize_int4(input, output, scale, lo, hi, zp) },
    };
    // The vector loop writes whole bytes of four values; the rest goes half by half.
    debug_assert!(done.is_multiple_of(4));
    quantize_int4_scalar(signed, &input[done..], &mut output[done / 2..], scale, zero_point);
}

pub(super) fn dequantize<T: QuantByte>(
    path: Path,
    input: &[T],
    output: &mut [f32],
    scale: f32,
    zero_point: T,
) {
    let done = match path {
        Path::Scalar => 0,
        #[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
        // SAFETY: the base vector instructions are part of every CPU of the architecture.
        _ => unsafe {
            simd::dequantize(bytes(input), output, T::SIGNED, scale, zero_point.to_i32())
        },
    };
    dequantize_scalar(&input[done..], &mut output[done..], scale, zero_point);
}

pub(super) fn requantize_row<T: QuantByte>(
    path: Path,
    row: &[i32],
    out: &mut [T],
    r: &RowRequant<'_>,
) {
    let done = match path {
        Path::Scalar => 0,
        #[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
        // SAFETY: the base vector instructions are part of every CPU of the architecture.
        _ => unsafe { simd::requantize_row(row, bytes_mut(out), T::SIGNED, r) },
    };
    requantize_row_scalar(&row[done..], &mut out[done..], &r.from(done));
}

pub(super) fn qlinear_add<T: QuantByte>(
    path: Path,
    a: &[T],
    b: &[T],
    b_is_scalar: bool,
    p: &QLinearParams,
    c: &mut [T],
) {
    let signed = T::SIGNED;
    match path {
        Path::Scalar => binary_raw(a, b, b_is_scalar, p, c, add_op),
        #[cfg(target_arch = "aarch64")]
        Path::Neon => {
            match super::add_fixed_point_parameters(p.scale_a / p.scale_c, p.scale_b / p.scale_c) {
                // SAFETY: NEON is part of every aarch64 CPU.
                Some(f) => unsafe {
                    neon::qlinear_add(bytes(a), bytes(b), b_is_scalar, signed, p, &f, bytes_mut(c))
                },
                None => binary_raw(a, b, b_is_scalar, p, c, add_op),
            }
        }
        #[cfg(target_arch = "x86_64")]
        // SAFETY: SSE2 is part of every x86_64 CPU.
        Path::Sse2 => unsafe {
            x86::qlinear_add_sse2(bytes(a), bytes(b), b_is_scalar, signed, p, bytes_mut(c))
        },
        #[cfg(target_arch = "x86_64")]
        Path::Avx2 | Path::Avx512F => {
            // SAFETY: the paths exist only on a CPU with AVX2 and FMA3.
            unsafe {
                x86::qlinear_add_avx2(bytes(a), bytes(b), b_is_scalar, signed, p, bytes_mut(c))
            }
        }
    }
}

pub(super) fn qlinear_mul<T: QuantByte>(
    path: Path,
    a: &[T],
    b: &[T],
    b_is_scalar: bool,
    p: &QLinearParams,
    c: &mut [T],
) {
    match path {
        Path::Scalar => binary_raw(a, b, b_is_scalar, p, c, mul_op),
        #[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
        // SAFETY: the base vector instructions are part of every CPU of the architecture.
        _ => unsafe {
            simd::qlinear_mul(bytes(a), bytes(b), b_is_scalar, T::SIGNED, p, bytes_mut(c))
        },
    }
}

pub(super) fn sum_images<T: QuantByte>(
    path: Path,
    input: &[T],
    image_size: usize,
    bias: i32,
    sums: &mut [i32],
) {
    match path {
        Path::Scalar => sum_images_scalar(input, image_size, bias, sums),
        #[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
        // SAFETY: the base vector instructions are part of every CPU of the architecture.
        _ => unsafe { simd::sum_images(bytes(input), T::SIGNED, image_size, bias, sums) },
    }
}

pub(super) fn sum_rows<T: QuantByte>(
    path: Path,
    image: &[T],
    rows: usize,
    stride: usize,
    bias: i32,
    sums: &mut [i32],
) {
    match path {
        Path::Scalar => sum_rows_scalar(image, rows, stride, bias, sums),
        #[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
        // SAFETY: the base vector instructions are part of every CPU of the architecture.
        _ => unsafe { simd::sum_rows(bytes(image), T::SIGNED, rows, stride, bias, sums) },
    }
}

pub(super) fn depthwise(
    path: Path,
    rows: &[&[u8]],
    filter: &[u8],
    output: &mut [i32],
    p: &DepthwiseParams,
) {
    let done = match path {
        Path::Scalar => 0,
        #[cfg(target_arch = "aarch64")]
        // SAFETY: NEON is part of every aarch64 CPU.
        Path::Neon => unsafe { neon::depthwise(rows, filter, output, p) },
        #[cfg(target_arch = "x86_64")]
        // SAFETY: SSE2 is part of every x86_64 CPU.
        Path::Sse2 => unsafe { x86::depthwise_sse2(rows, filter, output, p) },
        #[cfg(target_arch = "x86_64")]
        Path::Avx2 | Path::Avx512F => {
            // SAFETY: the paths exist only on a CPU with AVX2.
            unsafe { x86::depthwise_avx2(rows, filter, output, p) }
        }
    };
    depthwise_scalar(rows, filter, output, p, done..p.channels);
}
