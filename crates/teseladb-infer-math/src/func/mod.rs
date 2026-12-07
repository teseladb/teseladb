// Origin: 24f65d23f6ab83b812049c55d19583f27c471bde077a1d66f1db42e0b5e8ab97
//! Vectorized functions: exponential, logistic, hyperbolic tangent, error function, GELU, SiLU, softmax and its
//! logarithm, minimum and maximum, element-wise sum and product, rotary positions, transposition and the conversions
//! of 16-bit floats (026 FR-081, FR-117), translated from the original's math library.
//!
//! Each function takes the [`FloatKernel`] to run with and picks the original's kernel for it, as its platform table
//! does on that CPU: on x86_64, SSE2 and AVX run the generic kernels of four lanes and FMA3 the assembler kernels of
//! eight lanes with fused products, and the softmax's maximum and last step run the AVX kernels of eight lanes on
//! AVX and above; AVX-512F runs its kernels of sixteen lanes for the exponential, the softmax's sum of exponentials
//! and maximum, GELU and SiLU, and the FMA3 and AVX ones for the rest; AArch64 runs the NEON kernels; the scalar
//! kernel runs the same code on four plain lanes. The softmax and the transpose also come in the original's threaded
//! form, which splits the rows over a caller's [`Parallel`] (T280).

mod activate;
#[cfg(any(target_arch = "x86_64", test))]
mod avx512;
mod cast;
mod compute;
mod eltwise;
mod erf;
mod flash_split;
mod flashattn;
mod flashattn_gqa;
mod lanes;
mod logistic;
mod rotary;
mod tanh;
mod transpose;
#[cfg(any(target_arch = "x86_64", test))]
mod wide;

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests_avx512;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests_cast;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests_flashattn;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests_flashattn_gqa;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests_softmax_parts;

use std::ops::Range;

use crate::gemm::GemmError;
use crate::inplace::{Region, StridedMut, split_regions};
use crate::parallel::{Parallel, maximum_thread_count, partition_work, try_simple_parallel};
use crate::platform::FloatKernel;
pub use activate::{Activation, activation, activation_strided};
pub use flashattn::FlashAttention;
pub use flashattn_gqa::{FlashAttentionGqa, GqaAttentionBias};
use lanes::{Lanes, Portable4};
pub use transpose::TransposeElement;
#[cfg(target_arch = "x86_64")]
use wide::Wide;

/// Why a function did not run: the buffers do not match what it was asked to compute.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FuncError {
    /// A buffer holds fewer or more elements than the function reads or writes.
    Length {
        /// The elements the function needs.
        expected: usize,
        /// The elements the buffer holds.
        found: usize,
    },
    /// The rows of a softmax are empty or the input is not a whole number of rows of this width.
    RowWidth(usize),
    /// A rotary dimension that is not even.
    RotaryDim(usize),
    /// A block of the attention by blocks with no rows.
    BlockSize,
    /// A batch past the last one of the attention by blocks.
    Batch(usize),
    /// Query heads that the key-value heads do not divide into groups.
    Heads {
        /// The query heads.
        num_heads: usize,
        /// The key-value heads.
        kv_num_heads: usize,
    },
    /// A product of the attention by blocks was refused.
    Product(GemmError),
}

impl std::fmt::Display for FuncError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FuncError::Length { expected, found } => {
                write!(f, "a buffer of {found} elements where {expected} are needed")
            }
            FuncError::RowWidth(d) => write!(f, "rows of {d} elements do not divide the input"),
            FuncError::RotaryDim(d) => write!(f, "a rotary dimension of {d}, which is not even"),
            FuncError::BlockSize => f.write_str("a block of the attention with no rows"),
            FuncError::Batch(b) => write!(f, "batch {b} is past the last one of the attention"),
            FuncError::Heads { num_heads, kv_num_heads } => write!(
                f,
                "{num_heads} query heads do not split into groups of {kv_num_heads} key-value heads"
            ),
            FuncError::Product(e) => write!(f, "a product of the attention: {e}"),
        }
    }
}

impl std::error::Error for FuncError {}

/// The variant of [`softmax`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SoftmaxMode {
    /// The logarithm of the softmax.
    pub log: bool,
    /// The softmax with one more term, `exp(sink - max)`, in each row's sum, and the row's maximum at least `sink`.
    pub smooth: bool,
    /// The value of that term.
    pub sink: f32,
}

/// The kernels of the functions that need the integer operations, per [`FloatKernel`].
#[derive(Clone, Copy)]
enum IntLanes {
    Portable(Portable4),
    #[cfg(target_arch = "aarch64")]
    Neon(lanes::Neon),
    #[cfg(target_arch = "x86_64")]
    Sse2(lanes::Sse2),
    #[cfg(target_arch = "x86_64")]
    Fma3(lanes::Fma3),
}

fn int_lanes(kernel: FloatKernel) -> IntLanes {
    #[cfg(target_arch = "aarch64")]
    if let Some(t) = lanes::Neon::new(kernel) {
        return IntLanes::Neon(t);
    }
    #[cfg(target_arch = "x86_64")]
    if let Some(t) = lanes::Fma3::new(kernel) {
        return IntLanes::Fma3(t);
    }
    #[cfg(target_arch = "x86_64")]
    if let Some(t) = lanes::Sse2::new(kernel) {
        return IntLanes::Sse2(t);
    }
    let _ = kernel;
    IntLanes::Portable(Portable4)
}

/// The kernels of the softmax's maximum and last step, per [`FloatKernel`].
#[derive(Clone, Copy)]
enum FloatLanes {
    Portable(Portable4),
    #[cfg(target_arch = "aarch64")]
    Neon(lanes::Neon),
    #[cfg(target_arch = "x86_64")]
    Sse2(lanes::Sse2),
    #[cfg(target_arch = "x86_64")]
    Avx(lanes::Avx),
}

fn float_lanes(kernel: FloatKernel) -> FloatLanes {
    #[cfg(target_arch = "aarch64")]
    if let Some(t) = lanes::Neon::new(kernel) {
        return FloatLanes::Neon(t);
    }
    #[cfg(target_arch = "x86_64")]
    if let Some(t) = lanes::Avx::new(kernel) {
        return FloatLanes::Avx(t);
    }
    #[cfg(target_arch = "x86_64")]
    if let Some(t) = lanes::Sse2::new(kernel) {
        return FloatLanes::Sse2(t);
    }
    let _ = kernel;
    FloatLanes::Portable(Portable4)
}

/// Runs `$body` with `$v` bound to the integer-capable lanes of `$kernel`, inside a function compiled for them.
macro_rules! with_int_lanes {
    ($kernel:expr, $v:ident => $body:expr) => {
        match int_lanes($kernel) {
            IntLanes::Portable(t) => t.run(|$v| $body),
            #[cfg(target_arch = "aarch64")]
            IntLanes::Neon(t) => t.run(|$v| $body),
            #[cfg(target_arch = "x86_64")]
            IntLanes::Sse2(t) => t.run(|$v| $body),
            #[cfg(target_arch = "x86_64")]
            IntLanes::Fma3(t) => t.run(|$v| $body),
        }
    };
}

/// Runs `$body` with `$v` bound to the floating-point lanes of `$kernel`, inside a function compiled for them.
macro_rules! with_float_lanes {
    ($kernel:expr, $v:ident => $body:expr) => {
        match float_lanes($kernel) {
            FloatLanes::Portable(t) => t.run(|$v| $body),
            #[cfg(target_arch = "aarch64")]
            FloatLanes::Neon(t) => t.run(|$v| $body),
            #[cfg(target_arch = "x86_64")]
            FloatLanes::Sse2(t) => t.run(|$v| $body),
            #[cfg(target_arch = "x86_64")]
            FloatLanes::Avx(t) => t.run(|$v| $body),
        }
    };
}

/// `buffer[i] = f(buffer[i])`: `vector` on whole vectors; the rest with `scalar`, or with one vector over the rest
/// padded with zeros for the assembler kernels, which finish with a masked load and store.
#[inline(always)]
fn map_in_place<V: Lanes>(
    v: V,
    buffer: &mut [f32],
    vector: impl Fn(V::F) -> V::F,
    scalar: impl Fn(f32) -> f32,
) {
    let n = V::N;
    let whole = buffer.len() / n * n;
    for i in (0..whole).step_by(n) {
        let r = vector(v.load(&buffer[i..]));
        v.store(r, &mut buffer[i..]);
    }
    let rest = &mut buffer[whole..];
    if V::ASSEMBLER && !rest.is_empty() {
        let mut lanes = [0.0f32; 16];
        lanes[..rest.len()].copy_from_slice(rest);
        let r = vector(v.load(&lanes));
        v.store(r, &mut lanes);
        rest.copy_from_slice(&lanes[..rest.len()]);
        return;
    }
    for x in rest {
        *x = scalar(*x);
    }
}

/// [`map_in_place`] from `input` into `output`, of the same length.
#[inline(always)]
fn map<V: Lanes>(
    v: V,
    input: &[f32],
    output: &mut [f32],
    vector: impl Fn(V::F) -> V::F,
    scalar: impl Fn(f32) -> f32,
) {
    output.copy_from_slice(input);
    map_in_place(v, output, vector, scalar);
}

fn same_length(expected: usize, found: usize) -> Result<(), FuncError> {
    if expected == found { Ok(()) } else { Err(FuncError::Length { expected, found }) }
}

/// The exponential of each element of `input` into `output`, of the same length.
pub fn exp(kernel: FloatKernel, input: &[f32], output: &mut [f32]) -> Result<(), FuncError> {
    same_length(input.len(), output.len())?;
    #[cfg(target_arch = "x86_64")]
    if let Some(t) = wide::Avx512F::new(kernel) {
        t.run(|w| avx512::exp(w, input, output));
        return Ok(());
    }
    output.copy_from_slice(input);
    with_int_lanes!(kernel, v => compute::exp(v, output));
    Ok(())
}

/// The error function of each element of `input` into `output`, of the same length.
pub fn erf(kernel: FloatKernel, input: &[f32], output: &mut [f32]) -> Result<(), FuncError> {
    same_length(input.len(), output.len())?;
    with_int_lanes!(kernel, v => erf::kernel(v, input, output));
    Ok(())
}

/// The logistic function of each element of `input` into `output`, of the same length.
pub fn logistic(kernel: FloatKernel, input: &[f32], output: &mut [f32]) -> Result<(), FuncError> {
    same_length(input.len(), output.len())?;
    output.copy_from_slice(input);
    logistic_in_place(kernel, output);
    Ok(())
}

/// The hyperbolic tangent of each element of `input` into `output`, of the same length.
pub fn tanh(kernel: FloatKernel, input: &[f32], output: &mut [f32]) -> Result<(), FuncError> {
    same_length(input.len(), output.len())?;
    output.copy_from_slice(input);
    tanh_in_place(kernel, output);
    Ok(())
}

/// The hyperbolic tangent of each element of `data`, in place, as the original's call with the same buffer as input
/// and output.
pub fn tanh_in_place(kernel: FloatKernel, data: &mut [f32]) {
    with_int_lanes!(kernel, v => tanh::kernel(v, data));
}

/// The logistic function of each element of `data`, in place, as the original's call with the same buffer as input
/// and output.
pub fn logistic_in_place(kernel: FloatKernel, data: &mut [f32]) {
    with_int_lanes!(kernel, v => logistic::kernel(v, data));
}

/// GELU with the error function, `0.5 * x * (1 + erf(x / sqrt(2)))`, of each element.
pub fn gelu_erf(kernel: FloatKernel, input: &[f32], output: &mut [f32]) -> Result<(), FuncError> {
    same_length(input.len(), output.len())?;
    #[cfg(target_arch = "x86_64")]
    if let Some(t) = wide::Avx512F::new(kernel) {
        t.run(|w| avx512::gelu(w, input, output));
        return Ok(());
    }
    with_int_lanes!(kernel, v => erf::gelu(v, input, output));
    Ok(())
}

/// SiLU, `x * logistic(x)`, of each element.
pub fn silu(kernel: FloatKernel, input: &[f32], output: &mut [f32]) -> Result<(), FuncError> {
    same_length(input.len(), output.len())?;
    #[cfg(target_arch = "x86_64")]
    if let Some(t) = wide::Avx512F::new(kernel) {
        t.run(|w| avx512::silu(w, input, output));
        return Ok(());
    }
    with_int_lanes!(kernel, v => logistic::silu(v, input, output));
    Ok(())
}

/// The softmax, or its logarithm, of each row of `d` elements of `input` into `output`, of the same length.
pub fn softmax(
    kernel: FloatKernel,
    input: &[f32],
    output: &mut [f32],
    d: usize,
    mode: SoftmaxMode,
) -> Result<(), FuncError> {
    same_length(input.len(), output.len())?;
    if d == 0 || !input.len().is_multiple_of(d) {
        return Err(FuncError::RowWidth(d));
    }
    for (row, out) in input.chunks_exact(d).zip(output.chunks_exact_mut(d)) {
        let mut maximum = reduce_max(kernel, row);
        if mode.smooth && mode.sink > maximum {
            maximum = mode.sink;
        }
        let negative_maximum = -maximum;
        let temp = if mode.log { None } else { Some(&mut *out) };
        let mut sum = sum_exp(kernel, row, temp, negative_maximum);
        if mode.smooth {
            sum += (mode.sink + negative_maximum).exp();
        }
        if mode.log {
            let log = sum.ln();
            with_float_lanes!(kernel, v => compute::log_softmax_output(v, row, out, negative_maximum, log));
        } else {
            let scale = 1.0 / sum;
            with_float_lanes!(kernel, v => compute::softmax_output(v, out, scale));
        }
    }
    Ok(())
}

/// Elements a thread of a softmax takes at the least before another thread is used (`MinimumElementsPerThread`).
const SOFTMAX_ELEMENTS_PER_THREAD: usize = 16_384;

/// The tasks [`softmax_threaded`] splits `rows` rows of `d` elements into over `max_threads` threads: no more than the
/// rows, and one per 16,384 elements and one more (`MlasComputeSoftmax`).
#[must_use]
pub fn softmax_tasks(rows: usize, d: usize, max_threads: usize) -> usize {
    max_threads.max(1).min(rows).min(rows.saturating_mul(d) / SOFTMAX_ELEMENTS_PER_THREAD + 1)
}

/// [`softmax`] with its rows split over the threads of `parallel` as the original's `MlasComputeSoftmax` splits them:
/// [`softmax_tasks`] tasks, each a share of the rows ([`partition_work`](crate::parallel::partition_work)).
///
/// # Errors
///
/// Those of [`softmax`].
pub fn softmax_threaded(
    parallel: &dyn crate::parallel::Parallel,
    kernel: FloatKernel,
    input: &[f32],
    output: &mut [f32],
    d: usize,
    mode: SoftmaxMode,
) -> Result<(), FuncError> {
    same_length(input.len(), output.len())?;
    if d == 0 || !input.len().is_multiple_of(d) {
        return Err(FuncError::RowWidth(d));
    }
    let rows = input.len() / d;
    let tasks = softmax_tasks(rows, d, crate::parallel::maximum_thread_count(parallel));
    if tasks <= 1 {
        return softmax(kernel, input, output, d, mode);
    }
    let mut rest = output;
    let shares: Vec<_> = (0..tasks)
        .map(|task| {
            let share = crate::parallel::partition_work(task, tasks, rows);
            let (out, tail) = std::mem::take(&mut rest).split_at_mut(share.len() * d);
            rest = tail;
            let x = &input[share.start * d..share.end * d];
            move || softmax(kernel, x, out, d, mode)
        })
        .collect();
    crate::parallel::try_simple_parallel(parallel, shares)
}

/// The sum of `exp(x + negative_maximum)` over `input`, each term into `output` when there is one.
fn sum_exp(
    kernel: FloatKernel,
    input: &[f32],
    output: Option<&mut [f32]>,
    negative_maximum: f32,
) -> f32 {
    #[cfg(target_arch = "x86_64")]
    if let Some(t) = wide::Avx512F::new(kernel) {
        return t.run(|w| avx512::sum_exp(w, input, output, negative_maximum));
    }
    with_int_lanes!(kernel, v => compute::sum_exp(v, input, output, negative_maximum))
}

/// The softmax's second step on its own, as the original's kernel bench calls `MlasComputeSumExpF32Kernel` of a
/// kernel: `exp(x + negative_maximum)` of each element of `input` into `output`, of the same length, and their sum.
///
/// # Errors
///
/// [`FuncError::Length`] when `output` is not as long as `input`.
pub fn softmax_sum_exp(
    kernel: FloatKernel,
    input: &[f32],
    output: &mut [f32],
    negative_maximum: f32,
) -> Result<f32, FuncError> {
    same_length(input.len(), output.len())?;
    Ok(sum_exp(kernel, input, Some(output), negative_maximum))
}

/// The softmax's last step on its own, as the original's kernel bench calls `MlasComputeSoftmaxOutputF32Kernel` of a
/// kernel: each element of `buffer` times `scale`.
pub fn softmax_scale(kernel: FloatKernel, buffer: &mut [f32], scale: f32) {
    with_float_lanes!(kernel, v => compute::softmax_output(v, buffer, scale));
}

/// The largest element of `input`, or the lowest `f32` when it is empty.
#[must_use]
pub fn reduce_max(kernel: FloatKernel, input: &[f32]) -> f32 {
    #[cfg(target_arch = "x86_64")]
    if let Some(t) = wide::Avx512F::new(kernel) {
        return t.run(|w| avx512::reduce_max(w, input));
    }
    with_float_lanes!(kernel, v => compute::reduce_max(v, input))
}

/// The smallest and the largest element of `input`.
#[must_use]
pub fn min_max(kernel: FloatKernel, input: &[f32]) -> (f32, f32) {
    with_float_lanes!(kernel, v => compute::min_max(v, input))
}

fn check_binary(left: &[f32], right: &[f32], output: &[f32]) -> Result<(), FuncError> {
    same_length(output.len(), left.len())?;
    same_length(output.len(), right.len())
}

/// `output = left + right`, element by element.
pub fn eltwise_add(
    kernel: FloatKernel,
    left: &[f32],
    right: &[f32],
    output: &mut [f32],
) -> Result<(), FuncError> {
    check_binary(left, right, output)?;
    with_float_lanes!(kernel, v => eltwise::add(v, left, right, output));
    Ok(())
}

/// `output = left * right`, element by element.
pub fn eltwise_mul(
    kernel: FloatKernel,
    left: &[f32],
    right: &[f32],
    output: &mut [f32],
) -> Result<(), FuncError> {
    check_binary(left, right, output)?;
    with_float_lanes!(kernel, v => eltwise::mul(v, left, right, output));
    Ok(())
}

/// Both forms read the first half-row of each table.
fn check_rotary(input: &[f32], sin: &[f32], cos: &[f32], output: &[f32]) -> Result<(), FuncError> {
    let dim = input.len();
    if !dim.is_multiple_of(2) {
        return Err(FuncError::RotaryDim(dim));
    }
    same_length(dim, output.len())?;
    for t in [sin, cos] {
        if t.len() < dim / 2 {
            return Err(FuncError::Length { expected: dim / 2, found: t.len() });
        }
    }
    Ok(())
}

/// The rotary positions of one row of even length: each pair `(input[i], input[i + dim/2])`, or each neighbour pair
/// when `interleaved`, turned by the angle of `sin[k]` and `cos[k]` for its pair `k`; the tables hold at least half
/// the row.
pub fn rotary_one_row(
    kernel: FloatKernel,
    input: &[f32],
    sin: &[f32],
    cos: &[f32],
    interleaved: bool,
    output: &mut [f32],
) -> Result<(), FuncError> {
    check_rotary(input, sin, cos, output)?;
    match int_lanes(kernel) {
        #[cfg(target_arch = "aarch64")]
        IntLanes::Neon(t) => {
            t.run(|v| {
                rotary::kernel(v, rotary::Fusion::Second, input, sin, cos, interleaved, output)
            });
        }
        #[cfg(target_arch = "x86_64")]
        IntLanes::Fma3(t) => {
            t.run(|v| {
                rotary::kernel(v, rotary::Fusion::First, input, sin, cos, interleaved, output)
            });
        }
        _ => rotary::fallback(input, sin, cos, interleaved, output),
    }
    Ok(())
}

/// [`rotary_one_row`] element by element, the original's kernel of the CPUs without a vector one.
pub fn rotary_one_row_reference(
    input: &[f32],
    sin: &[f32],
    cos: &[f32],
    interleaved: bool,
    output: &mut [f32],
) -> Result<(), FuncError> {
    check_rotary(input, sin, cos, output)?;
    rotary::fallback(input, sin, cos, interleaved, output);
    Ok(())
}

/// The transpose of the `m` by `n` matrix `input` (row after row) into `output` (`n` rows of `m`).
pub fn transpose<T: TransposeElement>(
    input: &[T],
    output: &mut [T],
    m: usize,
    n: usize,
) -> Result<(), FuncError> {
    let len =
        m.checked_mul(n).ok_or(FuncError::Length { expected: usize::MAX, found: input.len() })?;
    same_length(len, input.len())?;
    same_length(len, output.len())?;
    let mut view = StridedMut::new(output, n, m, m)
        .map_err(|_| FuncError::Length { expected: len, found: len })?;
    transpose::transpose(input, &mut view, m, n);
    Ok(())
}

/// [`transpose`] with the rows of `input` split over the threads of `parallel` as the original's `MlasTranspose`:
/// `min(threads, m)` tasks, the rows shared with [`partition_work`], each task writing its columns of `output` in
/// place; one task runs on the calling thread.
///
/// # Errors
///
/// [`FuncError::Length`] when a buffer does not hold `m · n` elements.
pub fn transpose_threaded<T: TransposeElement + Send + Sync>(
    parallel: &dyn Parallel,
    input: &[T],
    output: &mut [T],
    m: usize,
    n: usize,
) -> Result<(), FuncError> {
    let tasks = maximum_thread_count(parallel).min(m);
    if tasks <= 1 {
        return transpose(input, output, m, n);
    }
    let len =
        m.checked_mul(n).ok_or(FuncError::Length { expected: usize::MAX, found: input.len() })?;
    same_length(len, input.len())?;
    same_length(len, output.len())?;
    let shares: Vec<Range<usize>> = (0..tasks).map(|t| partition_work(t, tasks, m)).collect();
    let regions: Vec<Region> = shares
        .iter()
        .map(|rows| Region { offset: rows.start, rows: n, cols: rows.len(), ld: m })
        .collect();
    let views = split_regions(output, &regions)
        .map_err(|_| FuncError::Length { expected: len, found: len })?;
    let work: Vec<_> = shares
        .into_iter()
        .zip(views)
        .map(|(rows, mut view)| {
            let input = &input[rows.start * n..rows.end * n];
            move || -> Result<(), FuncError> {
                transpose::transpose(input, &mut view, rows.len(), n);
                Ok(())
            }
        })
        .collect();
    try_simple_parallel(parallel, work)
}

/// 16-bit floats (their bits) to `f32`, exactly; the kernels with a conversion instruction (NEON, and F16C with
/// FMA3 and above) turn a signaling NaN into a quiet one, as the instruction does.
pub fn half_to_float(
    kernel: FloatKernel,
    input: &[u16],
    output: &mut [f32],
) -> Result<(), FuncError> {
    same_length(input.len(), output.len())?;
    cast::halves_to_floats(kernel, input, output);
    Ok(())
}

/// `f32` to 16-bit floats (their bits), rounded to the nearest even.
pub fn float_to_half(
    kernel: FloatKernel,
    input: &[f32],
    output: &mut [u16],
) -> Result<(), FuncError> {
    same_length(input.len(), output.len())?;
    cast::floats_to_halves(kernel, input, output);
    Ok(())
}
