// Origin: 421ad8f81f5da93c2988c9c14df9f0728e83a5b120b4e951c9899981ea980fa5
// Origin: 3a5771aa3d6782823c34e436692a0ebd35d2e53977f0ae43a1d88688ca6691f4
// Origin: d258da00a56d6d1d9b304b0acd5db4d0707b9547968bd0c4cfcc690d2bdf737e
// Origin: 5647f3e3e151d9904e95b9843ff084c90c4b77295fa9e6ab96f5edbe399532c1
// Origin: 835bbe0ec9554c19521cc4dfc5891b85b6cb6e1f8e4dc2984e3b85c510d3d08c
// Origin: 2b27ddf8a1828629fa05f348c279759f7c52b4e98ab9a4b75293d1097d6ed839
// Origin: 16fc4c55f77c897c3709cba193708e028c03e1c0085627e3f7ffe46dd3e295cc
// Origin: be1fa41e7074f86fe98afa6cbd77de8fcc149d4dbf3e831eda8357efa28cee4d
//! Quantization and dequantization of buffers (026 FR-081), from the original's `quantize`, `dequantize`, `qladd`,
//! `qlmul`, `qlgavgpool` and `qdwconv`: `QuantizeLinear` in 8, 16 and 4 bits, `DequantizeLinear`, the
//! requantization of a block of 32-bit sums, the quantized sum and product of two tensors, the quantized global
//! average pool and the quantized depthwise convolution, and the step that turns `i8` weights into `u8` ones before
//! the 16-bit sums of x86_64 (the original's `Int8TensorProto2Uint8`, research R5).
//!
//! Each routine takes the kernel of the original's platform table that the [`FloatKernel`] stands for: SSE2 on
//! every x86_64 CPU, AVX2 for the sum and the depthwise convolution from [`FloatKernel`] `fma3` up (the original
//! takes them in the step that checks AVX2 and FMA3), AVX-512F for the 8-bit quantization at `avx512f`, NEON on
//! aarch64, and the original's portable loops for `scalar`. The kernels give the same values as the scalar loops,
//! except where the original's instructions compute otherwise: the sum (a fixed-point sum on NEON, single-precision
//! sums on x86_64, fused on AVX2) and the conversion of the product on x86_64. The tests hold each one to its own
//! arithmetic.
//!
//! The 5×5 symmetric depthwise kernels of `qdwconv_kernelsize.cpp`, the whole of that file, are in
//! [`crate::conv`]. [`find_min_max_element`] runs the reduction kernels of `compute.cpp` and `min_max_elements.cpp`,
//! which live with the other reductions in [`crate::func`].

mod kernels;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;

use crate::platform::{FloatChoice, FloatKernel};

/// Why a routine refused its arguments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuantError {
    /// A buffer is shorter or longer than the shape needs.
    Length,
    /// The image of a global average pool has 2^24 values or more.
    ImageTooLarge,
    /// The scale of a global average pool, input scale over output scale and image size, is under 2^-32 or from 256
    /// up: its output would not depend on its input.
    ScaleOutOfRange,
    /// The element size of a padded buffer is not 1, 2, 4, 8 or 16 bytes.
    ElementSize,
}

mod sealed {
    pub trait Sealed {}
    impl Sealed for u8 {}
    impl Sealed for i8 {}
    impl Sealed for u16 {}
    impl Sealed for i16 {}
}

/// The width and sign of a quantized type, as the kernels store it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    U8,
    I8,
    U16,
    I16,
}

/// A quantized integer type: `u8`, `i8`, `u16` or `i16`.
pub trait QuantInt: Copy + PartialEq + std::fmt::Debug + Send + Sync + sealed::Sealed {
    /// The lowest value.
    const MIN: i32;
    /// The highest value.
    const MAX: i32;
    /// The value as a 32-bit integer.
    fn to_i32(self) -> i32;
    /// The low bits of `v`, as the original's casts take them.
    fn from_i32(v: i32) -> Self;
}

/// A quantized 8-bit type: `u8` or `i8`.
pub trait QuantByte: QuantInt {
    /// Whether the type has a sign.
    const SIGNED: bool;
}

/// The kind of a quantized type, from its width and its range.
fn kind<T: QuantInt>() -> Kind {
    match (std::mem::size_of::<T>(), T::MIN < 0) {
        (1, false) => Kind::U8,
        (1, true) => Kind::I8,
        (_, false) => Kind::U16,
        (_, true) => Kind::I16,
    }
}

macro_rules! quant_int {
    ($t:ty) => {
        impl QuantInt for $t {
            const MIN: i32 = <$t>::MIN as i32;
            const MAX: i32 = <$t>::MAX as i32;
            fn to_i32(self) -> i32 {
                i32::from(self)
            }
            fn from_i32(v: i32) -> Self {
                v as $t
            }
        }
    };
}

quant_int!(u8);
quant_int!(i8);
quant_int!(u16);
quant_int!(i16);

impl QuantByte for u8 {
    const SIGNED: bool = false;
}

impl QuantByte for i8 {
    const SIGNED: bool = true;
}

/// The kernel family of the original's platform table that a [`FloatKernel`] stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Path {
    Scalar,
    #[cfg(target_arch = "aarch64")]
    Neon,
    #[cfg(target_arch = "x86_64")]
    Sse2,
    /// AVX2 for the sum and the depthwise convolution, SSE2 for the rest.
    #[cfg(target_arch = "x86_64")]
    Avx2,
    /// AVX-512F for the 8-bit quantization, as [`Path::Avx2`] for the rest.
    #[cfg(target_arch = "x86_64")]
    Avx512F,
}

fn path(kernel: FloatKernel) -> Path {
    match kernel.choice() {
        FloatChoice::Scalar => Path::Scalar,
        #[cfg(target_arch = "aarch64")]
        FloatChoice::Neon => Path::Neon,
        #[cfg(target_arch = "x86_64")]
        FloatChoice::Sse2 | FloatChoice::Avx => Path::Sse2,
        #[cfg(target_arch = "x86_64")]
        FloatChoice::Fma3 => Path::Avx2,
        #[cfg(target_arch = "x86_64")]
        FloatChoice::Avx512F => Path::Avx512F,
    }
}

/// The smallest and the largest element of `input` (`MlasFindMinMaxElement`): `f32::MAX` and the lowest `f32` when it
/// is empty. The kernel is the platform table's: the AVX one of eight lanes from [`FloatKernel`] `avx` up, the generic
/// one of four lanes on SSE2 and NEON, and the same loop on four plain lanes for `scalar`.
#[must_use]
pub fn find_min_max_element(kernel: FloatKernel, input: &[f32]) -> (f32, f32) {
    crate::func::min_max(kernel, input)
}

fn same_length(a: usize, b: usize) -> Result<(), QuantError> {
    if a == b { Ok(()) } else { Err(QuantError::Length) }
}

// ---------------------------------------------------------------------------------------------------------------------
// QuantizeLinear.

/// The value of `x` quantized: divided by the scale, clamped to the range the zero point leaves (a value that is
/// not a number goes to its low end, as the original's `max` and `fmaxnm` give), rounded to the nearest even
/// integer and moved by the zero point.
fn quantize_value(x: f32, scale: f32, lo: f32, hi: f32, zero_point: i32) -> i32 {
    let v = x / scale;
    let v = if v.is_nan() { lo } else { v.max(lo) };
    v.min(hi).round_ties_even() as i32 + zero_point
}

/// `QuantizeLinear` (`MlasQuantizeLinear`): `output[i]` is `input[i] / scale` rounded to the nearest even integer,
/// plus `zero_point`, saturated to `T`.
pub fn quantize_linear<T: QuantInt>(
    kernel: FloatKernel,
    input: &[f32],
    output: &mut [T],
    scale: f32,
    zero_point: T,
) -> Result<(), QuantError> {
    same_length(input.len(), output.len())?;
    kernels::quantize(path(kernel), input, output, scale, zero_point);
    Ok(())
}

fn quantize_scalar<T: QuantInt>(input: &[f32], output: &mut [T], scale: f32, zero_point: T) {
    let zp = zero_point.to_i32();
    let (lo, hi) = ((T::MIN - zp) as f32, (T::MAX - zp) as f32);
    for (y, &x) in output.iter_mut().zip(input) {
        *y = T::from_i32(quantize_value(x, scale, lo, hi, zp));
    }
}

/// `QuantizeLinear` to 4 bits (`MlasQuantizeLinearS4`, `MlasQuantizeLinearU4`): value `i` goes to the low half of
/// byte `i / 2` when `i` is even and to its high half when it is odd. With an odd count the high half of the last byte
/// keeps what it had. `output` holds `input.len()` halves, rounded up.
pub fn quantize_linear_int4(
    kernel: FloatKernel,
    signed: bool,
    input: &[f32],
    output: &mut [u8],
    scale: f32,
    zero_point: i8,
) -> Result<(), QuantError> {
    same_length(input.len().div_ceil(2), output.len())?;
    kernels::quantize_int4(path(kernel), signed, input, output, scale, zero_point);
    Ok(())
}

/// The range of a 4-bit value.
fn int4_range(signed: bool) -> (i32, i32) {
    if signed { (-8, 7) } else { (0, 15) }
}

/// Sets half `i` of the packed buffer (`MlasSetInt4Element`).
fn set_int4(output: &mut [u8], i: usize, v: i32) {
    let shift = 4 * (i % 2);
    let byte = &mut output[i / 2];
    *byte = (*byte & !(0xf << shift)) | (((v & 0xf) as u8) << shift);
}

fn quantize_int4_scalar(
    signed: bool,
    input: &[f32],
    output: &mut [u8],
    scale: f32,
    zero_point: i8,
) {
    let (min, max) = int4_range(signed);
    let zp = i32::from(zero_point);
    let (lo, hi) = ((min - zp) as f32, (max - zp) as f32);
    for (i, &x) in input.iter().enumerate() {
        set_int4(output, i, quantize_value(x, scale, lo, hi, zp));
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// DequantizeLinear.

/// `DequantizeLinear` (`MlasDequantizeLinear`): `output[i]` is `(input[i] - zero_point) · scale`.
pub fn dequantize_linear<T: QuantByte>(
    kernel: FloatKernel,
    input: &[T],
    output: &mut [f32],
    scale: f32,
    zero_point: T,
) -> Result<(), QuantError> {
    same_length(input.len(), output.len())?;
    kernels::dequantize(path(kernel), input, output, scale, zero_point);
    Ok(())
}

fn dequantize_scalar<T: QuantByte>(input: &[T], output: &mut [f32], scale: f32, zero_point: T) {
    let zp = zero_point.to_i32();
    for (y, &x) in output.iter_mut().zip(input) {
        *y = (x.to_i32() - zp) as f32 * scale;
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// MlasRequantizeOutput.

/// The scale of a requantization.
#[derive(Clone, Copy, Debug)]
pub enum RequantScale<'a> {
    /// One scale for the whole matrix.
    PerTensor(f32),
    /// One scale per column of the whole matrix: the window's columns take theirs from `start_n` on.
    PerColumn(&'a [f32]),
}

/// How a block of sums becomes quantized values.
#[derive(Clone, Copy, Debug)]
pub struct Requant<'a> {
    /// One value per column of the whole matrix, added to each sum before the scale (wrapping, as the original's
    /// 32-bit additions); the window's columns take theirs from `start_n` on.
    pub bias: Option<&'a [i32]>,
    /// The scale of the sums.
    pub scale: RequantScale<'a>,
    /// The output zero point, taken in the output type as the original's cast takes it.
    pub zero_point: i32,
}

/// The block of a matrix a call works on: `count_m` rows from `start_m` and `count_n` columns from `start_n`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    /// The first row.
    pub start_m: usize,
    /// The first column.
    pub start_n: usize,
    /// The rows.
    pub count_m: usize,
    /// The columns.
    pub count_n: usize,
}

/// The requantization of one sum before the zero point: scaled, clamped to the range the zero point leaves (a value
/// that is not a number to its low end) and rounded to the nearest even integer.
fn requantize_round(sum: i32, scale: f32, lo: f32, hi: f32) -> i32 {
    let v = sum as f32 * scale;
    let v = if v.is_nan() { lo } else { v.max(lo) };
    v.min(hi).round_ties_even() as i32
}

/// The requantization of a block of 32-bit sums (`MlasRequantizeOutput`): each sum of the window, plus its column's
/// bias, scaled, rounded to the nearest even integer and moved by the zero point into `T`. `input` and `output` are
/// row-major with their leading dimensions.
pub fn requantize_output<T: QuantByte>(
    kernel: FloatKernel,
    input: &[i32],
    input_ld: usize,
    output: &mut [T],
    output_ld: usize,
    requant: &Requant<'_>,
    window: Window,
) -> Result<(), QuantError> {
    let Window { start_m, start_n, count_m, count_n } = window;
    let columns = start_n.checked_add(count_n).ok_or(QuantError::Length)?;
    let fits = |len: usize, ld: usize| {
        count_m == 0
            || count_n == 0
            || (columns <= ld
                && (start_m + count_m - 1).checked_mul(ld).and_then(|r| r.checked_add(columns))
                    <= Some(len))
    };
    if !fits(input.len(), input_ld) || !fits(output.len(), output_ld) {
        return Err(QuantError::Length);
    }
    if requant.bias.is_some_and(|b| b.len() < columns) {
        return Err(QuantError::Length);
    }
    if let RequantScale::PerColumn(s) = requant.scale
        && s.len() < columns
    {
        return Err(QuantError::Length);
    }
    if count_m == 0 || count_n == 0 {
        return Ok(());
    }
    let zero_point = T::from_i32(requant.zero_point).to_i32();
    let (lo, hi) = ((T::MIN - zero_point) as f32, (T::MAX - zero_point) as f32);
    for m in start_m..start_m + count_m {
        let row = &input[m * input_ld + start_n..m * input_ld + columns];
        let out = &mut output[m * output_ld + start_n..m * output_ld + columns];
        let row_requant = RowRequant {
            bias: requant.bias.map(|b| &b[start_n..columns]),
            scale: match requant.scale {
                RequantScale::PerTensor(s) => RowScale::Tensor(s),
                RequantScale::PerColumn(s) => RowScale::Column(&s[start_n..columns]),
            },
            lo,
            hi,
            zero_point,
        };
        kernels::requantize_row(path(kernel), row, out, &row_requant);
    }
    Ok(())
}

/// The scale of one row of a requantization.
#[derive(Clone, Copy, Debug)]
enum RowScale<'a> {
    Tensor(f32),
    Column(&'a [f32]),
}

/// One row of a requantization, its slices as long as the row.
#[derive(Clone, Copy, Debug)]
struct RowRequant<'a> {
    bias: Option<&'a [i32]>,
    scale: RowScale<'a>,
    lo: f32,
    hi: f32,
    zero_point: i32,
}

impl<'a> RowRequant<'a> {
    /// The same requantization from column `j` of the row on.
    fn from(&self, j: usize) -> RowRequant<'a> {
        RowRequant {
            bias: self.bias.map(|b| &b[j..]),
            scale: match self.scale {
                RowScale::Tensor(s) => RowScale::Tensor(s),
                RowScale::Column(s) => RowScale::Column(&s[j..]),
            },
            ..*self
        }
    }
}

fn requantize_row_scalar<T: QuantByte>(row: &[i32], out: &mut [T], r: &RowRequant<'_>) {
    for (j, (y, &x)) in out.iter_mut().zip(row).enumerate() {
        let sum = x.wrapping_add(r.bias.map_or(0, |b| b[j]));
        let scale = match r.scale {
            RowScale::Tensor(s) => s,
            RowScale::Column(s) => s[j],
        };
        *y = T::from_i32(requantize_round(sum, scale, r.lo, r.hi) + r.zero_point);
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// QLinearAdd and QLinearMul.

/// The scales and zero points of a quantized binary operation: `a` and `b` are the inputs, `c` the output.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct QLinearParams {
    /// The scale of `a`.
    pub scale_a: f32,
    /// The zero point of `a`.
    pub zero_point_a: i32,
    /// The scale of `b`.
    pub scale_b: f32,
    /// The zero point of `b`.
    pub zero_point_b: i32,
    /// The scale of `c`.
    pub scale_c: f32,
    /// The zero point of `c`.
    pub zero_point_c: i32,
}

impl QLinearParams {
    /// The parameters in the original's order.
    #[must_use]
    pub const fn new(
        scale_a: f32,
        zero_point_a: i32,
        scale_b: f32,
        zero_point_b: i32,
        scale_c: f32,
        zero_point_c: i32,
    ) -> QLinearParams {
        QLinearParams { scale_a, zero_point_a, scale_b, zero_point_b, scale_c, zero_point_c }
    }
}

/// The fixed-point form of a quantized sum on NEON (`MlasCalcQLinearAddParameters`): each centred input times its
/// multiplier, added in 32 bits and shifted right by `shift` with rounding. The original builds it for NEON alone;
/// the tests use it on every architecture as the arithmetic the NEON kernel is held to.
#[cfg(any(target_arch = "aarch64", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FixedPoint {
    pub(crate) shift: i32,
    pub(crate) multiplier_a: i32,
    pub(crate) multiplier_b: i32,
}

/// The fixed point for the ratios of the input scales to the output scale, if both fit: each ratio from 2^-14 up to
/// under 256, a shift of 13 to 31 set by the greater ratio, the multipliers under 2^22 and the greater one from 2^21.
///
/// The shift scales the greater ratio's mantissa to `[2^21, 2^22)`, so its multiplier is always from 2^21 and the
/// original's check of that bound always holds; only rounding up to 2^22 refuses a pair.
#[cfg(any(target_arch = "aarch64", test))]
pub(crate) fn add_fixed_point_parameters(ratio_a: f32, ratio_b: f32) -> Option<FixedPoint> {
    const MIN_RATIO: f32 = 1.0 / 16384.0;
    const MAX_RATIO: f32 = 256.0;
    let fits = |r: f32| (MIN_RATIO..MAX_RATIO).contains(&r);
    if !fits(ratio_a) || !fits(ratio_b) {
        return None;
    }
    let greater = ratio_a.max(ratio_b);
    let exponent = (greater.to_bits() >> 23) as i32 - 127;
    let shift = 21 - exponent;
    if !(13..=31).contains(&shift) {
        return None;
    }
    let multiplier = f32::from_bits(((shift + 127) as u32) << 23);
    let multiplier_a = (ratio_a * multiplier).round_ties_even() as i32;
    let multiplier_b = (ratio_b * multiplier).round_ties_even() as i32;
    let limit = 0x0040_0000;
    (multiplier_a < limit && multiplier_b < limit).then_some(FixedPoint {
        shift,
        multiplier_a,
        multiplier_b,
    })
}

fn binary_lengths<T>(a: &[T], b: &[T], b_is_scalar: bool, c: &[T]) -> Result<(), QuantError> {
    same_length(a.len(), c.len())?;
    same_length(b.len(), if b_is_scalar { 1 } else { a.len() })
}

/// `QLinearAdd` (`MlasQLinearAdd`): `c[i]` is the quantized `scale_a·(a[i] - za) + scale_b·(b[i] - zb)`; with
/// `b_is_scalar` the single value of `b` goes with every `a[i]`.
pub fn qlinear_add<T: QuantByte>(
    kernel: FloatKernel,
    a: &[T],
    b: &[T],
    b_is_scalar: bool,
    params: &QLinearParams,
    c: &mut [T],
) -> Result<(), QuantError> {
    binary_lengths(a, b, b_is_scalar, c)?;
    kernels::qlinear_add(path(kernel), a, b, b_is_scalar, params, c);
    Ok(())
}

/// `QLinearMul` (`MlasQLinearMul`): as [`qlinear_add`] with the product.
pub fn qlinear_mul<T: QuantByte>(
    kernel: FloatKernel,
    a: &[T],
    b: &[T],
    b_is_scalar: bool,
    params: &QLinearParams,
    c: &mut [T],
) -> Result<(), QuantError> {
    binary_lengths(a, b, b_is_scalar, c)?;
    kernels::qlinear_mul(path(kernel), a, b, b_is_scalar, params, c);
    Ok(())
}

/// The portable loop of the binary operations (`MlasQLinear*KernelRawHelper`): each input scaled, `op` in single
/// precision, divided by the output scale, clamped to the range the zero point leaves, moved by it and rounded.
fn binary_raw<T: QuantByte>(
    a: &[T],
    b: &[T],
    b_is_scalar: bool,
    p: &QLinearParams,
    c: &mut [T],
    op: fn(f32, f32) -> f32,
) {
    let lo = (T::MIN - p.zero_point_c) as f32;
    let hi = (T::MAX - p.zero_point_c) as f32;
    for (i, (y, &x)) in c.iter_mut().zip(a).enumerate() {
        let xb = b[if b_is_scalar { 0 } else { i }];
        let va = p.scale_a * (x.to_i32() - p.zero_point_a) as f32;
        let vb = p.scale_b * (xb.to_i32() - p.zero_point_b) as f32;
        let v = (op(va, vb) / p.scale_c).max(lo).min(hi);
        *y = T::from_i32((v + p.zero_point_c as f32).round_ties_even() as i32);
    }
}

fn add_op(x: f32, y: f32) -> f32 {
    x + y
}

fn mul_op(x: f32, y: f32) -> f32 {
    x * y
}

// ---------------------------------------------------------------------------------------------------------------------
// QLinearGlobalAveragePool.

/// The scales and zero points of a quantized pool.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PoolQuant {
    /// The scale of the input.
    pub input_scale: f32,
    /// The zero point of the input.
    pub input_zero_point: i32,
    /// The scale of the output.
    pub output_scale: f32,
    /// The zero point of the output.
    pub output_zero_point: i32,
}

/// The shape of a channels-last pool: `batch` images of `image_size` rows of `stride` values, of which the pool
/// takes the first `channels`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NhwcShape {
    /// The images.
    pub batch: usize,
    /// The rows of an image.
    pub image_size: usize,
    /// The values of a row.
    pub stride: usize,
    /// The values of a row the pool takes, from the first.
    pub channels: usize,
}

/// The number of elements of `element_size` bytes a buffer of `element_count` needs for the pool's kernels
/// (`MlasQLinearSafePaddingElementCount`): 256 bytes more, less one element.
pub fn safe_padding_element_count(
    element_size: usize,
    element_count: usize,
) -> Result<usize, QuantError> {
    if ![1, 2, 4, 8, 16].contains(&element_size) {
        return Err(QuantError::ElementSize);
    }
    Ok(element_count + (256 / element_size - 1))
}

/// The scale of the pool (`CheckQLinearGlobalAveragePoolScaleAndSize`).
fn pool_scale(q: &PoolQuant, image_size: usize) -> Result<f32, QuantError> {
    if image_size >= 0x0100_0000 {
        return Err(QuantError::ImageTooLarge);
    }
    let scale = q.input_scale / (q.output_scale * image_size as f32);
    if !(2.0_f32.powi(-32)..256.0).contains(&scale) {
        return Err(QuantError::ScaleOutOfRange);
    }
    Ok(scale)
}

/// The quantized global average pool of `channels` images of `image_size` values one after the other
/// (`MlasQLinearGlobalAveragePoolNchw`): each sum, less the input zero point times the image size, requantized with
/// the input scale over the output scale and the image size. `accumulate` holds at least `channels` sums.
pub fn global_average_pool_nchw<T: QuantByte>(
    kernel: FloatKernel,
    input: &[T],
    output: &mut [T],
    q: &PoolQuant,
    channels: usize,
    image_size: usize,
    accumulate: &mut [i32],
) -> Result<(), QuantError> {
    let scale = pool_scale(q, image_size)?;
    let needed = channels.checked_mul(image_size).ok_or(QuantError::Length)?;
    if input.len() < needed || output.len() < channels || accumulate.len() < channels {
        return Err(QuantError::Length);
    }
    let bias = (-q.input_zero_point).wrapping_mul(image_size as i32);
    let path = path(kernel);
    kernels::sum_images(path, &input[..needed], image_size, bias, &mut accumulate[..channels]);
    let requant = Requant {
        bias: None,
        scale: RequantScale::PerTensor(scale),
        zero_point: q.output_zero_point,
    };
    let window = Window { start_m: 0, start_n: 0, count_m: 1, count_n: channels };
    requantize_output(kernel, accumulate, channels, output, channels, &requant, window)
}

/// The quantized global average pool of channels-last images (`MlasQLinearGlobalAveragePoolNhwc`): for each image of
/// the batch, the first `channels` values of every row summed, then requantized as
/// [`global_average_pool_nchw`] does. The outputs of image `b` go to `output[b·stride..]`. `accumulate` holds at least
/// `channels` sums.
pub fn global_average_pool_nhwc<T: QuantByte>(
    kernel: FloatKernel,
    input: &[T],
    output: &mut [T],
    q: &PoolQuant,
    shape: NhwcShape,
    accumulate: &mut [i32],
) -> Result<(), QuantError> {
    let NhwcShape { batch, image_size, stride, channels } = shape;
    let scale = pool_scale(q, image_size)?;
    if channels > stride || accumulate.len() < channels {
        return Err(QuantError::Length);
    }
    if batch == 0 || channels == 0 {
        return Ok(());
    }
    let rows = batch.checked_mul(image_size).ok_or(QuantError::Length)?;
    let last = |count: usize| (count - 1).checked_mul(stride).and_then(|s| s.checked_add(channels));
    // `rows` is at least 1: the batch is, and an image of no value has an infinite scale, refused above.
    let input_end = last(rows);
    if input_end.is_none_or(|e| input.len() < e) || last(batch).is_none_or(|e| output.len() < e) {
        return Err(QuantError::Length);
    }
    let bias = (-q.input_zero_point).wrapping_mul(image_size as i32);
    let requant = Requant {
        bias: None,
        scale: RequantScale::PerTensor(scale),
        zero_point: q.output_zero_point,
    };
    let window = Window { start_m: 0, start_n: 0, count_m: 1, count_n: channels };
    let path = path(kernel);
    for b in 0..batch {
        let image = &input[b * image_size * stride..];
        kernels::sum_rows(path, image, image_size, stride, bias, &mut accumulate[..channels]);
        requantize_output(
            kernel,
            accumulate,
            channels,
            &mut output[b * stride..],
            channels,
            &requant,
            window,
        )?;
    }
    Ok(())
}

fn sum_images_scalar<T: QuantByte>(input: &[T], image_size: usize, bias: i32, sums: &mut [i32]) {
    for (c, s) in sums.iter_mut().enumerate() {
        let image = &input[c * image_size..(c + 1) * image_size];
        *s = image.iter().fold(bias, |acc, x| acc.wrapping_add(x.to_i32()));
    }
}

fn sum_rows_scalar<T: QuantByte>(
    image: &[T],
    rows: usize,
    stride: usize,
    bias: i32,
    sums: &mut [i32],
) {
    sums.fill(bias);
    for r in 0..rows {
        let row = &image[r * stride..r * stride + sums.len()];
        for (s, x) in sums.iter_mut().zip(row) {
            *s = s.wrapping_add(x.to_i32());
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// MlasConvDepthwise.

/// The zero points, signs and shape of a quantized depthwise convolution.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DepthwiseParams {
    /// The input zero point, taken in the input type as the original's cast takes it.
    pub input_zero_point: i32,
    /// Whether the input is `i8` (else `u8`).
    pub input_signed: bool,
    /// The filter zero point, taken in the filter type.
    pub filter_zero_point: i32,
    /// Whether the filter is `i8` (else `u8`).
    pub filter_signed: bool,
    /// The channels of a row.
    pub channels: usize,
    /// The outputs, each of `channels` sums.
    pub output_count: usize,
    /// The rows of an output.
    pub kernel_size: usize,
}

/// The quantized depthwise convolution (`MlasConvDepthwise`): output `o`, channel `c` is the 32-bit sum over the
/// kernel elements `k` of `(rows[o·kernel_size + k][c] - zx)·(filter[k·channels + c] - zw)`. The rows are the
/// original's indirection buffer, each at least `channels` bytes; the filter is in HW1O order. Bytes are read as
/// `i8` or `u8` by the signs of `params`.
pub fn conv_depthwise(
    kernel: FloatKernel,
    rows: &[&[u8]],
    filter: &[u8],
    output: &mut [i32],
    params: &DepthwiseParams,
) -> Result<(), QuantError> {
    let DepthwiseParams { channels, output_count, kernel_size, .. } = *params;
    let row_count = output_count.checked_mul(kernel_size).ok_or(QuantError::Length)?;
    let filter_len = channels.checked_mul(kernel_size).ok_or(QuantError::Length)?;
    let output_len = channels.checked_mul(output_count).ok_or(QuantError::Length)?;
    if rows.len() < row_count
        || rows[..row_count].iter().any(|r| r.len() < channels)
        || filter.len() < filter_len
        || output.len() < output_len
    {
        return Err(QuantError::Length);
    }
    let zero =
        |zp: i32, signed: bool| if signed { i32::from(zp as i8) } else { i32::from(zp as u8) };
    let p = DepthwiseParams {
        input_zero_point: zero(params.input_zero_point, params.input_signed),
        filter_zero_point: zero(params.filter_zero_point, params.filter_signed),
        ..*params
    };
    kernels::depthwise(
        path(kernel),
        &rows[..row_count],
        &filter[..filter_len],
        &mut output[..output_len],
        &p,
    );
    Ok(())
}

/// The value of a byte by its sign.
fn byte_value(b: u8, signed: bool) -> i32 {
    if signed { i32::from(b as i8) } else { i32::from(b) }
}

/// The sums of `channels.start..channels.end` of every output, one by one.
fn depthwise_scalar(
    rows: &[&[u8]],
    filter: &[u8],
    output: &mut [i32],
    p: &DepthwiseParams,
    channels: std::ops::Range<usize>,
) {
    for o in 0..p.output_count {
        let taps = &rows[o * p.kernel_size..(o + 1) * p.kernel_size];
        for c in channels.clone() {
            output[o * p.channels + c] = taps.iter().enumerate().fold(0_i32, |s, (k, row)| {
                let x = byte_value(row[c], p.input_signed) - p.input_zero_point;
                let w =
                    byte_value(filter[k * p.channels + c], p.filter_signed) - p.filter_zero_point;
                s.wrapping_add(x * w)
            });
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// The `i8` weights turned into `u8` ones.

/// The zero point of `u8` weights moved from `i8` ones that had none: the `i8` zero point 0 with its top bit flipped.
pub const S8_TO_U8_ZERO_POINT: u8 = 128;

/// The weights of a model moved from `i8` to `u8` (the original's `Int8TensorProto2Uint8`), each byte with its top
/// bit flipped, so that the 16-bit sums of the x86_64 kernels without VNNI do not saturate: done if a weight is
/// outside `[-64, 64]` or if `force`, else `None`. The zero point of the weights moves the same way with `force`.
#[must_use]
pub fn s8_weights_to_u8(weights: &[i8], force: bool) -> Option<Vec<u8>> {
    let outside = weights.iter().any(|w| !(-64..=64).contains(w));
    (force || outside).then(|| weights.iter().map(|&w| (w as u8) ^ 0x80).collect())
}
