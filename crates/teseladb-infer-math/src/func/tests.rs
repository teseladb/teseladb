// Origin: 105b66a98c5fd941c35ae4c9e85f2a49e9f580ed23be64f3793bb95c60af7f10
// Origin: d81e8ddd07f68f4950b2753e750dcb1f5dbf73529ac9280d82de497dd67a8128
// Origin: 9cb76cf7f228eb83e6c0162c263a49122a302f9624a0ab753948c637e8f8ee82
// Origin: a25f137735d470af2daee6ccfb8bf623a6459060cdbb1bb6b6f328a27752ec90
// Origin: b2ce50e32f29589345df4c41912b1abda6a2da9c2fd5bc9ac674f08d19089fdd
// Origin: 7da4ed7860ada68e70812bd2638595a9543be091f29d9c639ee2bef9fad860c0
//! The vectorized functions (026 T229, FR-128), from the original's tests of its activations, exponential and
//! softmax, element-wise sums and products, minimum and maximum, transposition and rotary positions.
//!
//! Every test runs with every kernel the CPU has, the scalar one included, and checks each result against a reference
//! computed in `f64` with the original's tolerances; the functions the original tests only through its operators
//! (`erf`, GELU, SiLU, the logistic function and `tanh` on random inputs) are checked the same way, with the same
//! tolerance as its exponential. The SIMD kernels also stay near the scalar one, element by element
//! ([`near_scalar`]). The original draws its inputs with `std::default_random_engine` seeded by the size; [`Lcg`] is that engine
//! (the multiplicative generator of the C++ library, 16807 modulo 2^31 - 1) and the uniform draw over it.

use super::{FuncError, SoftmaxMode};
use crate::platform::FloatKernel;

/// Under Miri the loops over every length keep a sample of them, the lengths around each vector width.
const MIRI: bool = cfg!(miri);

/// The lengths of the original's loops, 1 to 127, or their sample under Miri.
pub(super) fn lengths() -> Vec<usize> {
    if MIRI { vec![1, 9, 17] } else { (1..128).collect() }
}

/// The sides of the original's transposes, 1 to 32, or their sample under Miri.
pub(super) fn sides() -> Vec<usize> {
    if MIRI { vec![1, 5, 9] } else { (1..=32).collect() }
}

/// The original's absolute and relative tolerance of its exponential, softmax and element-wise tests.
const TOLERANCE: f32 = 1e-6;

/// How far, relative to the value, a SIMD kernel may land from the scalar one on the same element: the fused products
/// of FMA3 and NEON round once where the scalar kernel rounds twice, a few units of the last place.
const MAX_FROM_SCALAR: f32 = 5e-7;

/// The absolute part of that bound: the logistic function adds one half to a rational function near minus one half,
/// so below about 1e-4 the difference of the roundings is that of one half's last place, some 1e-7, scaled up to the
/// value of SiLU and GELU; the original's tolerance, 1e-6, covers it.
const MAX_FROM_SCALAR_ABS: f32 = TOLERANCE;

/// Whether a SIMD kernel's `got` is within the bound of the scalar kernel's `scalar`, or both are NaN.
pub(super) fn near_scalar(got: f32, scalar: f32) -> bool {
    let diff = (got - scalar).abs();
    diff <= MAX_FROM_SCALAR_ABS
        || diff <= scalar.abs() * MAX_FROM_SCALAR
        || (got.is_nan() && scalar.is_nan())
}

/// The original's random engine: `minstd_rand0` and the uniform `float` distribution over it.
pub(super) struct Lcg(u64);

impl Lcg {
    const MODULUS: u64 = 2_147_483_647;

    pub(super) fn new(seed: usize) -> Lcg {
        let s = (seed as u64) % Lcg::MODULUS;
        Lcg(if s == 0 { 1 } else { s })
    }

    fn next(&mut self) -> u64 {
        self.0 = (self.0 * 16_807) % Lcg::MODULUS;
        self.0
    }

    /// A draw in `[low, high)`, as `generate_canonical<float, 24>` over one value of the engine.
    pub(super) fn uniform(&mut self, low: f32, high: f32) -> f32 {
        let range = (Lcg::MODULUS - 1) as f32;
        let mut unit = (self.next() - 1) as f32 / range;
        if unit >= 1.0 {
            unit = 1.0 - f32::EPSILON / 2.0;
        }
        low + (high - low) * unit
    }

    pub(super) fn fill(&mut self, n: usize, low: f32, high: f32) -> Vec<f32> {
        (0..n).map(|_| self.uniform(low, high)).collect()
    }
}

pub(super) fn close(got: f32, expected: f32) -> bool {
    let diff = (got - expected).abs();
    diff <= TOLERANCE || diff <= expected.abs() * TOLERANCE || (got.is_nan() && expected.is_nan())
}

fn kernels() -> Vec<FloatKernel> {
    FloatKernel::available()
}

/// The error function in `f64`: its power series up to 4, where it converges with room to spare, and 1 past it,
/// where `erfc` is below half a unit of the last place of 1 in `f32`.
pub(super) fn erf_reference(x: f64) -> f64 {
    if x.abs() >= 4.0 {
        return x.signum();
    }
    let mut term = x;
    let mut sum = x;
    let x2 = x * x;
    for n in 1..200 {
        term *= -x2 / n as f64;
        let next = term / (2 * n + 1) as f64;
        sum += next;
        if next.abs() < 1e-18 {
            break;
        }
    }
    sum * 2.0 / std::f64::consts::PI.sqrt()
}

/// A function of one buffer into another, as [`super::exp`].
pub(super) type Unary = fn(FloatKernel, &[f32], &mut [f32]) -> Result<(), FuncError>;

/// How the absolute part of the tolerances grows with the input.
#[derive(Clone, Copy, PartialEq)]
enum Scale {
    /// The same for every input.
    Fixed,
    /// Times `|x|`, at least once: SiLU and GELU are `x` times the logistic function or an error function, whose
    /// absolute error, near 1e-7, the product scales.
    ByInput,
}

/// Checks `f` with every kernel against `reference` on the original's sizes, and each SIMD kernel against the scalar.
fn check_unary(name: &str, f: Unary, reference: fn(f64) -> f64, low: f32, high: f32, scale: Scale) {
    for n in lengths() {
        let input = Lcg::new(n).fill(n, low, high);
        let mut scalar = vec![f32::NAN; n];
        f(FloatKernel::scalar(), &input, &mut scalar).unwrap();
        for kernel in kernels() {
            let mut output = vec![f32::NAN; n];
            f(kernel, &input, &mut output).unwrap();
            for i in 0..n {
                let expected = reference(f64::from(input[i])) as f32;
                let factor = if scale == Scale::ByInput { input[i].abs().max(1.0) } else { 1.0 };
                assert!(
                    close(output[i] / factor, expected / factor),
                    "{name} {} @{i} of {n}: {} gave {}, expecting {expected}",
                    kernel.name(),
                    input[i],
                    output[i]
                );
                assert!(
                    near_scalar(output[i] / factor, scalar[i] / factor),
                    "{name} {} @{i} of {n}: {} gave {}, the scalar kernel {}",
                    kernel.name(),
                    input[i],
                    output[i],
                    scalar[i]
                );
            }
        }
    }
}

#[test]
fn exp_within_tolerance() {
    check_unary("exp", super::exp, f64::exp, -10.0, 10.0, Scale::Fixed);
}

#[test]
fn erf_within_tolerance() {
    check_unary("erf", super::erf, erf_reference, -5.0, 5.0, Scale::Fixed);
}

#[test]
fn logistic_within_tolerance() {
    let logistic = |x: f64| 1.0 / (1.0 + (-x).exp());
    check_unary("logistic", super::logistic, logistic, -20.0, 20.0, Scale::Fixed);
}

#[test]
fn tanh_within_tolerance() {
    check_unary("tanh", super::tanh, f64::tanh, -10.0, 10.0, Scale::Fixed);
}

#[test]
fn gelu_within_tolerance() {
    check_unary(
        "gelu",
        super::gelu_erf,
        |x| 0.5 * x * (1.0 + erf_reference(x * std::f64::consts::FRAC_1_SQRT_2)),
        -10.0,
        10.0,
        Scale::ByInput,
    );
}

#[test]
fn silu_within_tolerance() {
    check_unary("silu", super::silu, |x| x / (1.0 + (-x).exp()), -10.0, 10.0, Scale::ByInput);
}

/// The original's table of activations at the edges of the ranges of `tanh` and the logistic function: input, `tanh`
/// and logistic, as bits.
const ACTIVATION_TABLE: [[u32; 3]; 20] = [
    [0x0000_0001, 0x0000_0000, 0x3f00_0000],
    [0x8000_0001, 0x8000_0000, 0x3f00_0000],
    [0x7ff0_0002, 0x7ff0_0002, 0x7ff0_0002],
    [0xfff0_0002, 0xfff0_0002, 0xfff0_0002],
    [0x0000_0000, 0x0000_0000, 0x3f00_0000],
    [0x8000_0000, 0x8000_0000, 0x3f00_0000],
    [0x3e80_0000, 0x3e7a_cbf5, 0x3f0f_eacc],
    [0xbe80_0000, 0xbe7a_cbf5, 0x3ee0_2a67],
    [0x4080_0000, 0x3f7f_d40a, 0x3f7b_6541],
    [0xc080_0000, 0xbf7f_d40a, 0x3c93_57e0],
    [0x4120_0000, 0x3f80_0000, 0x3f7f_fd06],
    [0xc120_0000, 0xbf80_0000, 0x383e_6000],
    [0xc188_66eb, 0xbf80_0000, 0x3300_0000],
    [0xc188_69bb, 0xbf80_0000, 0x33c0_0000],
    [0xc188_52a8, 0xbf80_0000, 0x0000_0000],
    [0xc188_44aa, 0xbf80_0000, 0x0000_0000],
    [0x4188_66eb, 0x3f80_0000, 0x3f80_0000],
    [0x4188_69bb, 0x3f80_0000, 0x3f7f_fffe],
    [0x4188_52a8, 0x3f80_0000, 0x3f80_0000],
    [0x4188_44aa, 0x3f80_0000, 0x3f80_0000],
];

/// The original's comparison of its scalar activations: the same bits, the same value, a relative or absolute error
/// under 1e-6, or two NaNs.
fn activation_matches(got: f32, expected_bits: u32) -> bool {
    let expected = f32::from_bits(expected_bits);
    let error = ((got - expected) / expected).abs().min((got - expected).abs());
    got.to_bits() == expected_bits
        || got == expected
        || error < 0.000_001
        || (got.is_nan() && expected.is_nan())
}

#[test]
fn activation_table_one_element_at_a_time() {
    let functions: [(usize, Unary); 2] = [(1, super::tanh), (2, super::logistic)];
    for kernel in kernels() {
        for (column, f) in functions {
            for row in ACTIVATION_TABLE {
                let mut out = [f32::NAN];
                f(kernel, &[f32::from_bits(row[0])], &mut out).unwrap();
                assert!(
                    activation_matches(out[0], row[column]),
                    "{} column {column}: {:08x} gave {:08x}, expecting {:08x}",
                    kernel.name(),
                    row[0],
                    out[0].to_bits(),
                    row[column]
                );
            }
        }
    }
}

#[test]
fn activation_table_as_one_vector() {
    // The original runs this vector check too and leaves its comparison commented out; here each kernel's vector
    // results stay within the bound of the scalar kernel's, and a NaN stays a NaN.
    let input: Vec<f32> = ACTIVATION_TABLE.iter().map(|r| f32::from_bits(r[0])).collect();
    let functions: [Unary; 2] = [super::tanh, super::logistic];
    for f in functions {
        let mut scalar = vec![0.0; input.len()];
        f(FloatKernel::scalar(), &input, &mut scalar).unwrap();
        for kernel in kernels() {
            let mut out = vec![0.0; input.len()];
            f(kernel, &input, &mut out).unwrap();
            for i in 0..input.len() {
                assert!(
                    near_scalar(out[i], scalar[i]),
                    "{} @{i}: {} against the scalar {}",
                    kernel.name(),
                    out[i],
                    scalar[i]
                );
            }
        }
    }
}

/// The original's reference softmax, row by row, with its sums in `f64`.
fn reference_softmax(input: &[f32], d: usize, log: bool, smooth: bool) -> Vec<f32> {
    let mut output = vec![0.0f32; input.len()];
    for (row, out) in input.chunks(d).zip(output.chunks_mut(d)) {
        let mut maximum = row.iter().copied().fold(f32::MIN, f32::max);
        if smooth && maximum < 0.0 {
            maximum = 0.0;
        }
        let mut sum = 0.0f64;
        for (o, &x) in out.iter_mut().zip(row) {
            let e = (f64::from(x) - f64::from(maximum)).exp();
            sum += e;
            *o = e as f32;
        }
        if smooth {
            sum += f64::from((-maximum).exp());
        }
        if log {
            let scale = sum.ln() as f32;
            for (o, &x) in out.iter_mut().zip(row) {
                *o = x - maximum - scale;
            }
        } else {
            let scale = sum as f32;
            for o in out.iter_mut() {
                *o /= scale;
            }
        }
    }
    output
}

fn check_softmax(n: usize, d: usize, low: f32, high: f32) {
    let input = Lcg::new(n * d).fill(n * d, low, high);
    for kernel in kernels() {
        for (log, smooth) in [(false, true), (true, true), (false, false), (true, false)] {
            let mut output = vec![f32::NAN; n * d];
            let mode = SoftmaxMode { log, smooth, sink: 0.0 };
            super::softmax(kernel, &input, &mut output, d, mode).unwrap();
            let expected = reference_softmax(&input, d, log, smooth);
            for i in 0..n * d {
                assert!(
                    close(output[i], expected[i]),
                    "{} log {log} smooth {smooth} {n}/{d} @{i}: got {}, expecting {}",
                    kernel.name(),
                    output[i],
                    expected[i]
                );
            }
        }
    }
}

#[test]
fn softmax_one_row_of_every_width() {
    for d in lengths() {
        check_softmax(1, d, -10.0, 10.0);
    }
}

#[test]
fn softmax_several_rows() {
    if MIRI {
        check_softmax(2, 9, -150.0, 190.0);
        return;
    }
    check_softmax(3, 128, 20.0, 30.0);
    check_softmax(63, 95, -150.0, 190.0);
    check_softmax(16, 211, 20.0, 30.0);
}

#[test]
fn softmax_rejects_a_ragged_input() {
    let mut out = [0.0; 5];
    let mode = SoftmaxMode { log: false, smooth: false, sink: 0.0 };
    assert!(super::softmax(FloatKernel::scalar(), &[0.0; 5], &mut out, 2, mode).is_err());
    assert!(super::softmax(FloatKernel::scalar(), &[0.0; 4], &mut out[..4], 0, mode).is_err());
}

#[test]
fn min_max_of_every_length() {
    for n in lengths() {
        let input = Lcg::new(n).fill(n, -10.0, 10.0);
        let min_ref = input.iter().copied().fold(f32::MAX, f32::min);
        let max_ref = input.iter().copied().fold(f32::MIN, f32::max);
        for kernel in kernels() {
            let (min, max) = super::min_max(kernel, &input);
            assert!((min - min_ref).abs() <= TOLERANCE, "{} minimum of {n}", kernel.name());
            assert!((max - max_ref).abs() <= TOLERANCE, "{} maximum of {n}", kernel.name());
            assert_eq!(
                super::reduce_max(kernel, &input),
                max_ref,
                "{} reduce_max of {n}",
                kernel.name()
            );
        }
    }
}

#[test]
fn eltwise_add_and_mul() {
    for n in lengths() {
        for scalar in [None, Some(-5000.0f32)] {
            let mut rng = Lcg::new(n);
            let mut left = Vec::with_capacity(n);
            let mut right = Vec::with_capacity(n);
            for _ in 0..n {
                left.push(rng.uniform(-10.0, 10.0));
                let r = rng.uniform(-10.0, 10.0);
                right.push(scalar.unwrap_or(r));
            }
            for kernel in kernels() {
                let mut sum = vec![f32::NAN; n];
                let mut product = vec![f32::NAN; n];
                super::eltwise_add(kernel, &left, &right, &mut sum).unwrap();
                super::eltwise_mul(kernel, &left, &right, &mut product).unwrap();
                for i in 0..n {
                    assert!(close(sum[i], left[i] + right[i]), "{} add @{i} of {n}", kernel.name());
                    assert!(
                        close(product[i], left[i] * right[i]),
                        "{} mul @{i} of {n}",
                        kernel.name()
                    );
                }
            }
        }
    }
}

#[test]
fn eltwise_rejects_short_buffers() {
    let mut out = [0.0; 3];
    assert!(super::eltwise_add(FloatKernel::scalar(), &[1.0; 4], &[1.0; 4], &mut out).is_err());
    assert!(super::exp(FloatKernel::scalar(), &[1.0; 4], &mut out).is_err());
}

fn check_transpose<T: super::TransposeElement + PartialEq + std::fmt::Debug>(make: fn(usize) -> T) {
    for m in sides() {
        for n in sides() {
            let input: Vec<T> = (0..m * n).map(make).collect();
            let mut output = vec![make(usize::MAX); m * n];
            super::transpose(&input, &mut output, m, n).unwrap();
            for r in 0..m {
                for c in 0..n {
                    assert_eq!(output[c * m + r], input[r * n + c], "[{m},{n}] at ({r},{c})");
                }
            }
        }
    }
}

#[test]
fn transpose_every_type_and_shape() {
    // The original fills every element with the same pattern of 21 to 63; distinct values here also catch an element
    // written to the wrong place.
    check_transpose::<u32>(|i| i as u32);
    check_transpose::<u16>(|i| i as u16);
    check_transpose::<u8>(|i| (i % 251) as u8);
    check_transpose::<f32>(|i| i as f32);
    check_transpose::<i8>(|i| (i % 127) as i8);
    check_transpose::<i16>(|i| -(i as i16));
    check_transpose::<i32>(|i| -(i as i32));
    // A NaN with a payload keeps its bits: the blocks move bytes, never values.
    check_transpose::<u32>(|i| 0x7fa0_0000 | i as u32);
}

/// `transpose.cpp:1148-1156`: `min(threads, M)` tasks over the rows of the input, each writing its columns of the
/// output in place, the same bits as the transpose on one thread.
#[test]
fn threaded_transpose_splits_the_rows_as_the_original() {
    use crate::parallel::testing::Counting;
    fn tasks<T: super::TransposeElement + Send + Sync + PartialEq + std::fmt::Debug>(
        make: fn(usize) -> T,
        (m, n, threads): (usize, usize, usize),
    ) -> usize {
        let input: Vec<T> = (0..m * n).map(make).collect();
        let mut alone = vec![make(usize::MAX); m * n];
        super::transpose(&input, &mut alone, m, n).unwrap();
        let mut output = vec![make(usize::MAX); m * n];
        let pool = Counting::new(threads);
        super::transpose_threaded(&pool, &input, &mut output, m, n).unwrap();
        assert_eq!(output, alone, "[{m},{n}] on {threads} threads");
        pool.tasks.get()
    }
    // 4 threads over 19 rows: 4 tasks of 5, 5, 5 and 4 rows; the blocks of 8 and of 4 cross the shares' edges.
    assert_eq!(tasks::<u8>(|i| (i % 251) as u8, (19, 21, 4)), 4);
    assert_eq!(tasks::<u16>(|i| i as u16, (19, 21, 4)), 4);
    assert_eq!(tasks::<f32>(|i| i as f32, (19, 21, 4)), 4);
    // More threads than rows: one task per row.
    assert_eq!(tasks::<u8>(|i| (i % 251) as u8, (3, 40, 16)), 3);
    // One row, or one thread: the calling thread.
    assert_eq!(tasks::<u8>(|i| (i % 251) as u8, (1, 40, 16)), 0);
    assert_eq!(tasks::<u32>(|i| i as u32, (64, 64, 1)), 0);
}

#[test]
fn transpose_rejects_a_wrong_shape() {
    let mut out = [0u8; 6];
    assert!(super::transpose(&[0u8; 6], &mut out, 4, 2).is_err());
}

/// The original's comparison of its rotary positions: a relative error under 0.5 %, or two NaNs.
fn close_enough(actual: f32, expected: f32) -> bool {
    if actual.is_nan() {
        return expected.is_nan();
    }
    let diff = (actual - expected).abs();
    let top = actual.abs().max(expected.abs());
    let ratio = if top > 0.0001 { diff / top } else { 0.0 };
    ratio < 0.005
}

#[test]
fn rotary_positions_against_the_fallback() {
    let dims: &[usize] = if MIRI { &[6, 42] } else { &[6, 16, 24, 32, 42, 64, 70] };
    for &dim in dims {
        for interleaved in [false, true] {
            let input: Vec<f32> = (0..dim).map(|i| i as f32 + 1.0).collect();
            let table = if interleaved { dim / 2 } else { dim };
            let theta: Vec<f32> = (0..table)
                .map(|i| 10000f64.powf(f64::from(-2.0f32 * i as f32 / dim as f32)) as f32)
                .collect();
            let sin: Vec<f32> = theta.iter().map(|t| t.sin()).collect();
            let cos: Vec<f32> = theta.iter().map(|t| t.cos()).collect();
            let mut expected = vec![0.0; dim];
            super::rotary_one_row_reference(&input, &sin, &cos, interleaved, &mut expected)
                .unwrap();
            for kernel in kernels() {
                let mut output = vec![f32::NAN; dim];
                super::rotary_one_row(kernel, &input, &sin, &cos, interleaved, &mut output)
                    .unwrap();
                for i in 0..dim {
                    assert!(
                        close_enough(output[i], expected[i]),
                        "{} dim {dim} interleaved {interleaved} @{i}: {} against {}",
                        kernel.name(),
                        output[i],
                        expected[i]
                    );
                }
            }
        }
    }
}

#[test]
fn rotary_rejects_an_odd_dimension() {
    let mut out = [0.0; 5];
    assert!(
        super::rotary_one_row(
            FloatKernel::scalar(),
            &[1.0; 5],
            &[0.0; 5],
            &[1.0; 5],
            false,
            &mut out
        )
        .is_err()
    );
}

#[test]
fn half_and_float_round_trip() {
    let step = if MIRI { 4093 } else { 1 };
    let halves: Vec<u16> =
        (0..=u16::MAX).step_by(step).chain([0x0001, 0x7c00, 0xfc00, 0x7e00]).collect();
    let mut floats = vec![0.0f32; halves.len()];
    super::half_to_float(FloatKernel::scalar(), &halves, &mut floats).unwrap();
    let mut back = vec![0u16; halves.len()];
    super::float_to_half(FloatKernel::scalar(), &floats, &mut back).unwrap();
    for (i, (&h, &b)) in halves.iter().zip(&back).enumerate() {
        if floats[i].is_nan() {
            assert!(b & 0x7c00 == 0x7c00 && b & 0x03ff != 0, "NaN {h:04x} came back as {b:04x}");
        } else {
            assert_eq!(h, b, "half {h:04x} came back as {b:04x} through {}", floats[i]);
        }
    }
    let mut known = [0u16; 6];
    super::float_to_half(
        FloatKernel::scalar(),
        &[1.0, -2.0, 65504.0, 1e-8, 70000.0, 0.333_333_34],
        &mut known,
    )
    .unwrap();
    assert_eq!(known, [0x3c00, 0xc000, 0x7bff, 0x0000, 0x7c00, 0x3555]);
    let mut smallest = [0.0f32; 1];
    super::half_to_float(FloatKernel::scalar(), &[0x0001], &mut smallest).unwrap();
    // 2^-24, written by its bits: Miri gives `powi` a random error of a few units of the last place.
    assert_eq!(smallest[0], f32::from_bits(0x3380_0000));
}

#[test]
fn softmax_threaded_splits_rows_as_the_original() {
    use crate::parallel::testing::Counting;
    // No more tasks than threads, rows, and one per 16,384 elements and one more.
    assert_eq!(super::softmax_tasks(1000, 10, 8), 1);
    assert_eq!(super::softmax_tasks(1000, 100, 8), 7);
    assert_eq!(super::softmax_tasks(3, 100_000, 8), 3);
    assert_eq!(super::softmax_tasks(1000, 100, 1), 1);
    // The runs, split by the elements, not split, and split by the rows. Under Miri, where the first set ran for
    // minutes, only the second, which splits the same three ways over 65,000 elements; natively both.
    let original: &[(usize, usize, usize)] = &[(1000, 100, 7), (1000, 10, 0), (5, 40_000, 5)];
    let small: &[(usize, usize, usize)] = &[(24, 1000, 2), (100, 10, 0), (2, 20_000, 2)];
    let sets: &[&[(usize, usize, usize)]] = if MIRI { &[small] } else { &[original, small] };
    for &(rows, d, tasks) in sets.iter().copied().flatten() {
        let x: Vec<f32> = (0..rows * d).map(|i| ((i * 37) % 101) as f32 / 17.0).collect();
        for log in [false, true] {
            let mode = SoftmaxMode { log, smooth: false, sink: 0.0 };
            let mut whole = vec![0.0; x.len()];
            super::softmax(FloatKernel::scalar(), &x, &mut whole, d, mode).unwrap();
            let pool = Counting::new(8);
            let mut split = vec![0.0; x.len()];
            super::softmax_threaded(&pool, FloatKernel::scalar(), &x, &mut split, d, mode).unwrap();
            assert_eq!(whole, split);
            assert_eq!(pool.tasks.get(), tasks);
        }
    }
}

#[test]
fn rows_of_no_width_or_that_do_not_divide_the_input_are_refused_split_or_not() {
    let pool = crate::parallel::testing::Counting::new(4);
    let input = [1.0f32; 6];
    let mut output = [0.0f32; 6];
    for d in [0, 4] {
        let refused = super::softmax_threaded(
            &pool,
            FloatKernel::scalar(),
            &input,
            &mut output,
            d,
            SoftmaxMode { log: false, smooth: false, sink: 0.0 },
        );
        assert_eq!(refused, Err(FuncError::RowWidth(d)));
    }
    assert_eq!(output, [0.0; 6]);
}

#[test]
fn a_rotary_table_shorter_than_half_the_row_is_refused() {
    let (input, mut output) = ([1.0f32; 4], [0.0f32; 4]);
    let (short, whole) = ([0.5f32; 1], [0.5f32; 2]);
    for (sin, cos) in [(&short[..], &whole[..]), (&whole[..], &short[..])] {
        let refused =
            super::rotary_one_row(FloatKernel::scalar(), &input, sin, cos, false, &mut output);
        assert_eq!(refused, Err(FuncError::Length { expected: 2, found: 1 }));
        let refused = super::rotary_one_row_reference(&input, sin, cos, true, &mut output);
        assert_eq!(refused, Err(FuncError::Length { expected: 2, found: 1 }));
    }
    assert_eq!(output, [0.0; 4]);
}

#[test]
fn an_activation_of_no_row_or_no_column_touches_nothing() {
    let mut buffer = [3.0f32; 0];
    for (m, n) in [(0, 4), (4, 0)] {
        super::activation(
            FloatKernel::scalar(),
            super::Activation::Relu,
            &mut buffer,
            None,
            m,
            n,
            4,
        );
    }
}

#[test]
fn every_refusal_of_the_functions_describes_itself() {
    let messages = [
        FuncError::Length { expected: 4, found: 3 },
        FuncError::RowWidth(5),
        FuncError::RotaryDim(7),
        FuncError::BlockSize,
        FuncError::Batch(2),
        FuncError::Heads { num_heads: 6, kv_num_heads: 4 },
        FuncError::Product(crate::gemm::GemmError::ShortA),
    ]
    .map(|e| e.to_string());
    assert_eq!(
        messages,
        [
            "a buffer of 3 elements where 4 are needed",
            "rows of 5 elements do not divide the input",
            "a rotary dimension of 7, which is not even",
            "a block of the attention with no rows",
            "batch 2 is past the last one of the attention",
            "6 query heads do not split into groups of 4 key-value heads",
            "a product of the attention: matrix A ends before its last row",
        ]
    );
}
