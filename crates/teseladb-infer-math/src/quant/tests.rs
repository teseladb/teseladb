// Origin: b209244ecb3d314a16ca65ecfb4b535f268a65758adae88e91c355debc34db13
// Origin: 4fe03a6199271dd11ec8a5909ad19a66e4d7bef5312c751737875d08821390b3
// Origin: 469f6d4969c5bded19e05b273bd49aca9fadc41b5f0500f24d34cc96ec2fb510
// Origin: 83a2e300f72e080a214d6c954c3049aae2a4f09cf389a85f9d2dfe8d80100d29
// Origin: a25f137735d470af2daee6ccfb8bf623a6459060cdbb1bb6b6f328a27752ec90
//! Tests of the quantization of buffers (026 T231): the original's tests of `QuantizeLinear` (8, 16 and 4 bits),
//! `DequantizeLinear`, `QLinearAdd`, `QLinearMul`, the quantized global average pool and `MlasFindMinMaxElement`,
//! with their sizes, zero points and scales, run on every kernel the CPU has. Each kernel is held to the original's reference within the
//! original's tolerance, and to the arithmetic of its own instructions exactly: the fixed-point sum of NEON, the
//! `cvtps2dq` and the fused products of x86_64, the conversion of NEON that saturates. The requantization of a block,
//! the quantized depthwise convolution and the step that turns `i8` weights into `u8` ones have no unit test in the
//! original; they are compared here with a scalar version of the original's arithmetic.
//!
//! The generator is a small deterministic one, not the original's `std::default_random_engine`: the tests compare
//! each kernel with a reference computed on the same values, so only the spread of the values matters. The original's
//! test of the average pool compares the first output alone (its index never moves); every output is compared here.

use super::{
    DepthwiseParams, NhwcShape, PoolQuant, QLinearParams, QuantByte, QuantError, QuantInt, Requant,
    RequantScale, S8_TO_U8_ZERO_POINT, Window, add_fixed_point_parameters, conv_depthwise,
    dequantize_linear, find_min_max_element, global_average_pool_nchw, global_average_pool_nhwc,
    qlinear_add, qlinear_mul, quantize_linear, quantize_linear_int4, requantize_output,
    s8_weights_to_u8, safe_padding_element_count,
};
use crate::miri_sample::{runs, walk};
use crate::platform::FloatKernel;

/// Under Miri, every this many cases of a table run.
const MIRI_STRIDE: usize = 97;

/// A small deterministic generator.
struct Lcg(u64);

impl Lcg {
    fn new(seed: usize) -> Lcg {
        Lcg(seed as u64 ^ 0x9e37_79b9_7f4a_7c15)
    }

    fn next(&mut self) -> u32 {
        self.0 =
            self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) as u32
    }

    /// A value of `[lo, hi)`.
    fn float(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (self.next() as f32 / 4_294_967_296.0) * (hi - lo)
    }

    /// A value of `[lo, hi]`.
    fn int(&mut self, lo: i32, hi: i32) -> i32 {
        lo + (u64::from(self.next()) % (hi - lo + 1) as u64) as i32
    }
}

/// The kernels of the CPU, the scalar one first. Under Miri the NEON kernels run the instructions the interpreter
/// lacks lane by lane (`kernels::neon::lanes`); Miri checks the SSE2 and AVX2 kernels on x86_64.
fn kernels() -> Vec<FloatKernel> {
    FloatKernel::available()
}

#[test]
fn the_tests_run_the_vector_kernels_of_the_architecture() {
    let names: Vec<&str> = kernels().iter().map(|k| k.name()).collect();
    assert_eq!(names[0], "scalar");
    if cfg!(target_arch = "aarch64") {
        assert!(names.contains(&"neon"), "{names:?}");
    }
    if cfg!(target_arch = "x86_64") {
        assert!(names.contains(&"sse2"), "{names:?}");
    }
}

fn is_x86(kernel: FloatKernel) -> bool {
    matches!(kernel.name(), "sse2" | "avx" | "fma3" | "avx512f")
}

/// `nearbyintf` in the default rounding mode.
fn nearby(v: f32) -> f32 {
    v.round_ties_even()
}

/// `cvtps2dq`: to the nearest, ties to even; a value out of the range of `i32` or not a number gives `i32::MIN`.
fn cvt_x86(v: f32) -> i32 {
    let r = v.round_ties_even();
    if r.is_nan() || r >= 2_147_483_648.0 || r < -2_147_483_648.0 { i32::MIN } else { r as i32 }
}

/// `fcvtns`: to the nearest, ties to even, saturated; not a number gives 0.
fn cvt_neon(v: f32) -> i32 {
    v.round_ties_even() as i32
}

fn sat16(v: i32) -> i32 {
    v.clamp(i32::from(i16::MIN), i32::from(i16::MAX))
}

fn sat<T: QuantInt>(v: i32) -> T {
    T::from_i32(v.clamp(T::MIN, T::MAX))
}

// ---------------------------------------------------------------------------------------------------------------------
// QuantizeLinear (test_quantizelinear.cpp).

/// The original's reference: `nearbyintf(x / scale) + zero_point`, clamped to the type.
fn quantize_reference<T: QuantInt>(x: f32, scale: f32, zero_point: T) -> T {
    let v = nearby(x / scale) + zero_point.to_i32() as f32;
    T::from_i32(v.clamp(T::MIN as f32, T::MAX as f32) as i32)
}

fn quantize_case<T: QuantInt>(kernel: FloatKernel, n: usize) {
    let mut g = Lcg::new(n);
    let min = g.float(-10.0, -10e-3);
    let max = g.float(10e-3, 10.0);
    let scale = (max - min) / 512.0;
    let zero_point = T::from_i32(g.int(T::MIN, T::MAX));
    let input: Vec<f32> = (0..n).map(|_| g.float(min, max)).collect();
    let mut output = vec![T::from_i32(0); n];
    quantize_linear(kernel, &input, &mut output, scale, zero_point).expect("same lengths");
    for (i, (&x, &y)) in input.iter().zip(&output).enumerate() {
        let want = quantize_reference(x, scale, zero_point);
        assert_eq!(y, want, "{} size {n} index {i}", kernel.name());
    }
}

#[test]
fn quantize_every_type_matches_the_reference_on_every_kernel() {
    for kernel in kernels() {
        for n in (1..=512).filter(|&n| runs(n, MIRI_STRIDE)) {
            quantize_case::<i8>(kernel, n);
            quantize_case::<u8>(kernel, n);
            quantize_case::<i16>(kernel, n);
            quantize_case::<u16>(kernel, n);
        }
    }
}

/// Rounding: ties go to the even integer before the zero point is added, the ends of the type clamp, infinities go
/// to the ends and a value that is not a number to the lowest value of the type (the original's `max` keeps its
/// second operand when the first is not a number).
fn quantize_rounding_case<T: QuantInt>(kernel: FloatKernel) {
    let zero_point = T::from_i32(if T::MIN < 0 { 3 } else { 100 });
    let zp = zero_point.to_i32();
    let cases: [(f32, i32); 12] = [
        (0.5, zp),
        (1.5, zp + 2),
        (2.5, zp + 2),
        (-0.5, zp),
        (-1.5, zp - 2),
        (-2.5, zp - 2),
        (0.499_999_97, zp),
        (1e30, T::MAX),
        (-1e30, T::MIN),
        (f32::INFINITY, T::MAX),
        (f32::NEG_INFINITY, T::MIN),
        (f32::NAN, T::MIN),
    ];
    // Every length so that each value goes through the vector loop and through the tail.
    for lead in 0..17 {
        let input: Vec<f32> =
            std::iter::repeat_n(0.0, lead).chain(cases.iter().map(|c| c.0)).collect();
        let mut output = vec![T::from_i32(0); input.len()];
        quantize_linear(kernel, &input, &mut output, 1.0, zero_point).expect("same lengths");
        for (i, &(x, want)) in cases.iter().enumerate() {
            assert_eq!(output[lead + i].to_i32(), want, "{} lead {lead} x {x}", kernel.name());
        }
    }
}

#[test]
fn quantize_rounds_ties_to_even_and_clamps_on_every_kernel() {
    for kernel in kernels() {
        quantize_rounding_case::<i8>(kernel);
        quantize_rounding_case::<u8>(kernel);
        quantize_rounding_case::<i16>(kernel);
        quantize_rounding_case::<u16>(kernel);
    }
}

fn quantize_int4_case(kernel: FloatKernel, signed: bool, n: usize) {
    let (lo, hi) = if signed { (-8, 7) } else { (0, 15) };
    let mut g = Lcg::new(n);
    let min = g.float(-10.0, -10e-3);
    let max = g.float(10e-3, 10.0);
    let scale = (max - min) / 32.0;
    let zero_point = g.int(lo, hi) as i8;
    let input: Vec<f32> = (0..n).map(|_| g.float(min, max)).collect();
    // A byte whose free half must stay as it was.
    let mut output = vec![0xa5_u8; n.div_ceil(2)];
    quantize_linear_int4(kernel, signed, &input, &mut output, scale, zero_point).expect("lengths");
    for (i, &x) in input.iter().enumerate() {
        let v = (nearby(x / scale) + f32::from(zero_point)).clamp(lo as f32, hi as f32) as i32;
        let nibble = i32::from(output[i / 2] >> (4 * (i % 2))) & 0xf;
        let got = if signed { (nibble << 28) >> 28 } else { nibble };
        assert_eq!(got, v, "{} signed {signed} size {n} index {i}", kernel.name());
    }
    if !n.is_multiple_of(2) {
        assert_eq!(
            output[n / 2] >> 4,
            0xa,
            "{} size {n}: the free half was written",
            kernel.name()
        );
    }
}

#[test]
fn quantize_int4_matches_the_reference_on_every_kernel() {
    for kernel in kernels() {
        for n in (1..=512).filter(|&n| runs(n, MIRI_STRIDE)) {
            quantize_int4_case(kernel, true, n);
            quantize_int4_case(kernel, false, n);
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// DequantizeLinear (test_dequantizelinear.cpp).

fn dequantize_case<T: QuantByte>(kernel: FloatKernel, n: usize) {
    let mut g = Lcg::new(n);
    let min = g.float(-10.0, -10e-3);
    let max = g.float(10e-3, 10.0);
    let scale = (max - min) / 512.0;
    let zero_point = T::from_i32(g.int(T::MIN, T::MAX));
    let input: Vec<T> = (0..n).map(|_| T::from_i32(g.int(T::MIN, T::MAX))).collect();
    let mut output = vec![0.0; n];
    dequantize_linear(kernel, &input, &mut output, scale, zero_point).expect("same lengths");
    for (i, (&x, &y)) in input.iter().zip(&output).enumerate() {
        let want = (x.to_i32() - zero_point.to_i32()) as f32 * scale;
        assert_eq!(y.to_bits(), want.to_bits(), "{} size {n} index {i}", kernel.name());
    }
}

#[test]
fn dequantize_matches_the_reference_exactly_on_every_kernel() {
    for kernel in kernels() {
        for n in (1..=512).filter(|&n| runs(n, MIRI_STRIDE)) {
            dequantize_case::<i8>(kernel, n);
            dequantize_case::<u8>(kernel, n);
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// MlasRequantizeOutput.

/// The original's requantization of one value: the scaled sum clamped to the range the zero point leaves, rounded
/// to the nearest even integer, then moved by the zero point.
fn requantize_model<T: QuantInt>(sum: i32, scale: f32, zero_point: i32) -> T {
    let v = sum as f32 * scale;
    let v = v.max((T::MIN - zero_point) as f32).min((T::MAX - zero_point) as f32);
    T::from_i32(v.round_ties_even() as i32 + zero_point)
}

fn requantize_case<T: QuantByte>(
    kernel: FloatKernel,
    g: &mut Lcg,
    (rows, cols): (usize, usize),
    window: Window,
    (bias, per_column): (bool, bool),
) {
    let Window { start_m, start_n, count_m, count_n } = window;
    let (ldi, ldo) = (cols + 3, cols + 5);
    let ends = [i32::MIN, i32::MAX, 0, -1];
    let input: Vec<i32> = (0..rows * ldi)
        .map(|i| if i % 11 == 0 { ends[i / 11 % 4] } else { g.int(-40_000, 40_000) })
        .collect();
    let biases: Vec<i32> =
        (0..cols).map(|i| if i % 7 == 0 { i32::MAX } else { g.int(-9_000, 9_000) }).collect();
    let scales: Vec<f32> = (0..cols).map(|_| g.float(1e-4, 0.02)).collect();
    let zero_point = T::from_i32(g.int(T::MIN, T::MAX));
    let mut output = vec![T::from_i32(0x5a); rows * ldo];
    let scale = if per_column {
        RequantScale::PerColumn(&scales)
    } else {
        RequantScale::PerTensor(scales[0])
    };
    let requant = Requant {
        bias: if bias { Some(&biases[..]) } else { None },
        scale,
        zero_point: zero_point.to_i32(),
    };
    requantize_output(kernel, &input, ldi, &mut output, ldo, &requant, window)
        .expect("the window fits");
    for m in 0..rows {
        for n in 0..ldo {
            let got = output[m * ldo + n];
            let inside = (start_m..start_m + count_m).contains(&m)
                && (start_n..start_n + count_n).contains(&n);
            if !inside {
                assert_eq!(got, T::from_i32(0x5a), "{} wrote outside at {m},{n}", kernel.name());
                continue;
            }
            let sum = input[m * ldi + n].wrapping_add(if bias { biases[n] } else { 0 });
            let s = if per_column { scales[n] } else { scales[0] };
            let want: T = requantize_model(sum, s, zero_point.to_i32());
            assert_eq!(got, want, "{} at {m},{n} window {window:?}", kernel.name());
        }
    }
}

#[test]
fn requantize_matches_the_scalar_arithmetic_on_every_kernel() {
    let mut g = Lcg::new(7);
    let mut case = 0;
    for kernel in kernels() {
        for &(rows, cols) in &[(1, 1), (2, 3), (3, 16), (4, 37), (2, 70)] {
            for window in [
                Window { start_m: 0, start_n: 0, count_m: rows, count_n: cols },
                Window {
                    start_m: rows - 1,
                    start_n: cols / 2,
                    count_m: 1,
                    count_n: cols - cols / 2,
                },
                Window { start_m: 0, start_n: 1.min(cols - 1), count_m: rows, count_n: 0 },
            ] {
                for flags in [(false, false), (true, false), (false, true), (true, true)] {
                    case += 1;
                    if runs(case, 7) {
                        requantize_case::<u8>(kernel, &mut g, (rows, cols), window, flags);
                        requantize_case::<i8>(kernel, &mut g, (rows, cols), window, flags);
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// QLinearAdd and QLinearMul (test_qlinear_binaryop.cpp).

/// How a kernel adds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AddArithmetic {
    /// The portable loop: scale each value, add, divide, clamp, round.
    Raw,
    /// NEON: a 32-bit fixed-point sum and a rounding shift, or the portable loop when the scales do not fit.
    FixedPoint,
    /// SSE2: `zc - (ra·za + rb·zb) + a·ra + b·rb` in single precision and `cvtps2dq`.
    Float,
    /// AVX2: the same with fused products.
    Fused,
}

fn add_arithmetic(kernel: FloatKernel) -> AddArithmetic {
    match kernel.name() {
        "neon" => AddArithmetic::FixedPoint,
        "sse2" | "avx" => AddArithmetic::Float,
        "fma3" | "avx512f" => AddArithmetic::Fused,
        _ => AddArithmetic::Raw,
    }
}

/// The values of the scalar loop of the original (`MlasQLinear*KernelRawHelper`), for `op` the sum or the product.
fn raw_model<T: QuantInt>(a: T, b: T, p: &QLinearParams, op: fn(f32, f32) -> f32) -> T {
    let lo = (T::MIN - p.zero_point_c) as f32;
    let hi = (T::MAX - p.zero_point_c) as f32;
    let va = p.scale_a * (a.to_i32() - p.zero_point_a) as f32;
    let vb = p.scale_b * (b.to_i32() - p.zero_point_b) as f32;
    let vc = (op(va, vb) / p.scale_c).max(lo).min(hi);
    T::from_i32(nearby(vc + p.zero_point_c as f32) as i32)
}

/// The value of an element under the arithmetic of a kernel's sum.
fn add_model<T: QuantInt>(
    arith: AddArithmetic,
    a: T,
    b: T,
    p: &QLinearParams,
    scalar_b: bool,
) -> T {
    let ratio_a = p.scale_a / p.scale_c;
    let ratio_b = p.scale_b / p.scale_c;
    let fixed =
        p.zero_point_c as f32 - (ratio_a * p.zero_point_a as f32 + ratio_b * p.zero_point_b as f32);
    let (fa, fb) = (a.to_i32() as f32, b.to_i32() as f32);
    match arith {
        AddArithmetic::Raw => raw_model(a, b, p, |x, y| x + y),
        AddArithmetic::FixedPoint => {
            let Some(f) = add_fixed_point_parameters(ratio_a, ratio_b) else {
                return raw_model(a, b, p, |x, y| x + y);
            };
            let za = T::from_i32(p.zero_point_a).to_i32();
            let zb = T::from_i32(p.zero_point_b).to_i32();
            let acc = (a.to_i32() - za)
                .wrapping_mul(f.multiplier_a)
                .wrapping_add((b.to_i32() - zb).wrapping_mul(f.multiplier_b));
            let acc = acc.wrapping_add(acc >> 31);
            let shifted = ((i64::from(acc) + (1_i64 << (f.shift - 1))) >> f.shift) as i32;
            let c = sat16(sat16(shifted) + i32::from(p.zero_point_c as i16));
            sat(c)
        }
        AddArithmetic::Float => {
            let r = if scalar_b {
                (fixed + fb * ratio_b) + fa * ratio_a
            } else {
                (fixed + fa * ratio_a) + fb * ratio_b
            };
            sat(sat16(cvt_x86(r)))
        }
        AddArithmetic::Fused => {
            let r = if scalar_b {
                fa.mul_add(ratio_a, fixed + fb * ratio_b)
            } else {
                fa.mul_add(ratio_a, fb.mul_add(ratio_b, fixed))
            };
            sat(sat16(cvt_x86(r)))
        }
    }
}

/// The value of an element under the arithmetic of a kernel's product: the portable loop, or the vector one of NEON
/// and SSE2 (an exact 32-bit product of the centred values, scaled by `sa·sb/sc` and moved by `zc` in single
/// precision), which differ in their conversion to integer.
fn mul_model<T: QuantInt>(kernel: FloatKernel, a: T, b: T, p: &QLinearParams) -> T {
    let vector = |cvt: fn(f32) -> i32| {
        let ratio = p.scale_a * p.scale_b / p.scale_c;
        let za = i32::from(p.zero_point_a as i16);
        let zb = i32::from(p.zero_point_b as i16);
        let product = (a.to_i32() - za) * (b.to_i32() - zb);
        sat(sat16(cvt(p.zero_point_c as f32 + ratio * product as f32)))
    };
    match kernel.name() {
        "neon" => vector(cvt_neon),
        _ if is_x86(kernel) => vector(cvt_x86),
        _ => raw_model(a, b, p, |x, y| x * y),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BinaryOp {
    Add,
    Mul,
}

fn binary_case<T: QuantByte>(
    kernel: FloatKernel,
    op: BinaryOp,
    n: usize,
    scalar_b: bool,
    p: &QLinearParams,
) {
    let mut g = Lcg::new(n);
    let b_len = if scalar_b { 1 } else { n };
    let mut a = Vec::with_capacity(n);
    let mut b = Vec::with_capacity(b_len);
    if scalar_b {
        b.push(T::from_i32(g.int(T::MIN, T::MAX)));
    }
    for _ in 0..n {
        a.push(T::from_i32(g.int(T::MIN, T::MAX)));
        if !scalar_b {
            b.push(T::from_i32(g.int(T::MIN, T::MAX)));
        }
    }
    let mut c = vec![T::from_i32(0); n];
    let run = match op {
        BinaryOp::Add => qlinear_add,
        BinaryOp::Mul => qlinear_mul,
    };
    run(kernel, &a, &b, scalar_b, p, &mut c).expect("lengths");
    let f: fn(f32, f32) -> f32 = match op {
        BinaryOp::Add => |x, y| x + y,
        BinaryOp::Mul => |x, y| x * y,
    };
    for i in 0..n {
        let bi = b[if scalar_b { 0 } else { i }];
        // The original's reference and its tolerance of one.
        let va = p.scale_a * (a[i].to_i32() - p.zero_point_a) as f32;
        let vb = p.scale_b * (bi.to_i32() - p.zero_point_b) as f32;
        let want =
            ((nearby(f(va, vb) / p.scale_c) + p.zero_point_c as f32) as i32).clamp(T::MIN, T::MAX);
        let diff = c[i].to_i32() - want;
        assert!(
            (-1..=1).contains(&diff),
            "{} scalar_b {scalar_b} @{i} of {n}: {:?} {:?} {p:?} gave {} want {want}",
            kernel.name(),
            a[i].to_i32(),
            bi.to_i32(),
            c[i].to_i32()
        );
        // The kernel's own arithmetic, exactly.
        let exact = match op {
            BinaryOp::Add => add_model(add_arithmetic(kernel), a[i], bi, p, scalar_b),
            BinaryOp::Mul => mul_model(kernel, a[i], bi, p),
        };
        assert_eq!(c[i], exact, "{} scalar_b {scalar_b} @{i} of {n} {p:?}", kernel.name());
    }
}

fn binary_grid(op: BinaryOp) {
    const ZERO_POINTS: [u8; 7] = [0, 18, 75, 128, 157, 231, 255];
    const C_SCALES: [f32; 2] = [18.0, 90.0];
    for kernel in kernels() {
        let offered = walk(MIRI_STRIDE * 61, |w| {
            for &za in &ZERO_POINTS {
                for &zb in &ZERO_POINTS {
                    for &zc in &ZERO_POINTS {
                        for &sc in &C_SCALES {
                            for n in 1..128 {
                                w.offer(
                                    || (za, zb, zc, sc, n),
                                    |(za, zb, zc, sc, n)| {
                                        let pu = QLinearParams::new(
                                            10.0,
                                            i32::from(za),
                                            10.0,
                                            i32::from(zb),
                                            sc,
                                            i32::from(zc),
                                        );
                                        let ps = QLinearParams::new(
                                            10.0,
                                            i32::from(za as i8),
                                            10.0,
                                            i32::from(zb as i8),
                                            sc,
                                            i32::from(zc as i8),
                                        );
                                        for scalar_b in [false, true] {
                                            binary_case::<u8>(kernel, op, n, scalar_b, &pu);
                                            binary_case::<i8>(kernel, op, n, scalar_b, &ps);
                                        }
                                    },
                                );
                            }
                        }
                    }
                }
            }
        });
        assert_eq!(offered, 7 * 7 * 7 * 2 * 127);
    }
}

#[test]
fn qlinear_add_matches_the_reference_and_its_arithmetic_on_every_kernel() {
    binary_grid(BinaryOp::Add);
}

#[test]
fn qlinear_mul_matches_the_reference_and_its_arithmetic_on_every_kernel() {
    binary_grid(BinaryOp::Mul);
}

#[test]
fn the_fixed_point_sum_takes_the_scales_the_original_takes() {
    // A ratio below 2^-14 or from 256 up leaves the fixed point.
    assert!(add_fixed_point_parameters(6.0e-5, 0.5).is_none());
    assert!(add_fixed_point_parameters(0.5, 256.0).is_none());
    // The greater ratio sets the shift: 0.5 is 2^-1, so the shift is 22 and the multipliers are 0.5·2^22 and
    // 0.25·2^22.
    let f = add_fixed_point_parameters(0.5, 0.25).expect("in range");
    assert_eq!((f.shift, f.multiplier_a, f.multiplier_b), (22, 1 << 21, 1 << 20));
    // A greater ratio from 2^8 down to 2^-10 keeps the shift within 13 to 31.
    assert!(add_fixed_point_parameters(255.0, 1.0).is_some());
    assert!(add_fixed_point_parameters(2.0e-4, 1.0e-4).is_none());
    // A greater ratio whose mantissa rounds up to 2^22 leaves the fixed point, whichever input it belongs to.
    let below_two = f32::from_bits(2.0_f32.to_bits() - 1);
    assert!(add_fixed_point_parameters(below_two, 1.0).is_none());
    assert!(add_fixed_point_parameters(1.0, below_two).is_none());
    // The greater multiplier is always from 2^21, so the second one may be small.
    for (a, b) in [(0.25, 0.5), (1.0e-3, 3.0), (7.0, 7.0), (0.0, 1.0)] {
        let Some(f) = add_fixed_point_parameters(a, b) else { continue };
        assert!(f.multiplier_a.max(f.multiplier_b) >= 1 << 21, "{a} {b}: {f:?}");
    }
    let f = add_fixed_point_parameters(0.25, 0.5).expect("in range");
    assert_eq!((f.multiplier_a, f.multiplier_b), (1 << 20, 1 << 21));
    // Scales that leave the fixed point still add right on every kernel.
    let p = QLinearParams::new(1e-6, 3, 0.5, 7, 0.25, 128);
    for kernel in kernels() {
        for n in [1, 15, 16, 33] {
            binary_case::<u8>(kernel, BinaryOp::Add, n, false, &p);
            binary_case::<u8>(kernel, BinaryOp::Add, n, true, &p);
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// QLinearGlobalAveragePool (test_qlinear_gavgpool.cpp).

/// The original's reference for `batch × channels × image` values.
fn gavgpool_reference<T: QuantByte>(
    x: &[T],
    (batch, channels, image): (usize, usize, usize),
    channel_last: bool,
    q: &PoolQuant,
) -> Vec<T> {
    let bias = -q.input_zero_point * image as i32;
    let (stride_image, stride_channel) = if channel_last { (channels, 1) } else { (1, image) };
    let mut y = Vec::with_capacity(batch * channels);
    for b in 0..batch {
        for c in 0..channels {
            let base = b * image * channels + c * stride_channel;
            let sum: i32 =
                (0..image).map(|i| x[base + i * stride_image].to_i32()).sum::<i32>() + bias;
            let r = nearby(q.input_scale * sum as f32 / image as f32 / q.output_scale) as i32
                + q.output_zero_point;
            y.push(T::from_i32(r.clamp(T::MIN, T::MAX)));
        }
    }
    y
}

/// One case of the original's table: `stride` channels in the tensor, pooled `channel` at a time in NHWC.
fn gavgpool_case<T: QuantByte>(
    kernel: FloatKernel,
    channel_last: bool,
    (batch, stride, channel, image): (usize, usize, usize, usize),
    q: &PoolQuant,
) {
    let n = batch * stride * image;
    let mut g = Lcg::new(n);
    let input: Vec<T> = (0..n).map(|_| T::from_i32(g.int(T::MIN, T::MAX))).collect();
    let gold = gavgpool_reference(&input, (batch, stride, image), channel_last, q);
    let mut output = vec![T::from_i32(0); batch * stride];
    if channel_last {
        let mut acc = vec![0; safe_padding_element_count(4, channel).expect("size")];
        let mut tc = 0;
        while tc < stride {
            let shape =
                NhwcShape { batch, image_size: image, stride, channels: channel.min(stride - tc) };
            global_average_pool_nhwc(kernel, &input[tc..], &mut output[tc..], q, shape, &mut acc)
                .expect("valid shape");
            tc += channel;
        }
    } else {
        let mut acc = vec![0; safe_padding_element_count(4, batch * stride).expect("size")];
        global_average_pool_nchw(kernel, &input, &mut output, q, batch * stride, image, &mut acc)
            .expect("valid shape");
    }
    let scale = q.input_scale / (q.output_scale * image as f32);
    let (stride_image, stride_channel) = if channel_last { (stride, 1) } else { (1, image) };
    for (i, (&got, &want)) in output.iter().zip(&gold).enumerate() {
        let diff = (got.to_i32() - want.to_i32()).abs();
        let what = format!(
            "{} {} {batch}x[C={stride}-{channel}]x{image} {q:?} @{i}",
            kernel.name(),
            if channel_last { "Nhwc" } else { "Nchw" }
        );
        assert!(diff <= 1, "{what}: got {} want {}", got.to_i32(), want.to_i32());
        // The kernel's own arithmetic: the exact sum, then the requantization of the original.
        let (b, c) = (i / stride, i % stride);
        let base = b * image * stride + c * stride_channel;
        let sum = (0..image).fold(-q.input_zero_point * image as i32, |s, k| {
            s.wrapping_add(input[base + k * stride_image].to_i32())
        });
        assert_eq!(got, requantize_model::<T>(sum, scale, q.output_zero_point), "{what}");
    }
}

fn gavgpool_grid<T: QuantByte>(zero_points: &[i32]) {
    const SCALES: [f32; 2] = [18.0, 90.0];
    const BATCH: [usize; 2] = [1, 3];
    const STRIDE: [usize; 4] = [7, 8, 63, 256];
    const IMAGE: [usize; 3] = [7, 8, 64];
    for kernel in kernels() {
        walk(MIRI_STRIDE * 24, |w| {
            for channel_last in [false, true] {
                for &b in &BATCH {
                    for &xzp in zero_points {
                        for &yzp in zero_points {
                            for &xs in &SCALES {
                                for &ys in &SCALES {
                                    let q = PoolQuant {
                                        input_scale: xs,
                                        input_zero_point: xzp,
                                        output_scale: ys,
                                        output_zero_point: yzp,
                                    };
                                    for &image in &IMAGE {
                                        for &s in &STRIDE {
                                            w.offer(
                                                || (b, s, s, image),
                                                |shape| {
                                                    gavgpool_case::<T>(
                                                        kernel,
                                                        channel_last,
                                                        shape,
                                                        &q,
                                                    )
                                                },
                                            );
                                            if channel_last && s > 32 {
                                                w.offer(
                                                    || (b, s, 32, image),
                                                    |shape| {
                                                        gavgpool_case::<T>(kernel, true, shape, &q)
                                                    },
                                                );
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        });
    }
}

#[test]
fn global_average_pool_i8_matches_the_reference_on_every_kernel() {
    gavgpool_grid::<i8>(&[-128, -110, 1, 103, 127]);
}

#[test]
fn global_average_pool_u8_matches_the_reference_on_every_kernel() {
    gavgpool_grid::<u8>(&[0, 18, 128, 231, 255]);
}

#[test]
fn global_average_pool_refuses_what_the_original_refuses() {
    let kernel = FloatKernel::scalar();
    let input = [0_u8; 16];
    let mut output = [0_u8; 2];
    let mut acc = [0; 300];
    let q = |input_scale| PoolQuant {
        input_scale,
        input_zero_point: 0,
        output_scale: 1.0,
        output_zero_point: 0,
    };
    // An image of 2^24 values or more.
    let big = global_average_pool_nchw(kernel, &input, &mut output, &q(1.0), 0, 1 << 24, &mut acc);
    assert_eq!(big, Err(QuantError::ImageTooLarge));
    // A scale of 256 or more, or under 2^-32, gives a constant output.
    let high = global_average_pool_nchw(kernel, &input, &mut output, &q(256.0), 2, 1, &mut acc);
    assert_eq!(high, Err(QuantError::ScaleOutOfRange));
    let low = global_average_pool_nchw(kernel, &input, &mut output, &q(1e-10), 2, 8, &mut acc);
    assert_eq!(low, Err(QuantError::ScaleOutOfRange));
    // Buffers shorter than the shape.
    let short = global_average_pool_nchw(kernel, &input, &mut output, &q(1.0), 2, 9, &mut acc);
    assert_eq!(short, Err(QuantError::Length));
    let few = global_average_pool_nchw(kernel, &input, &mut output, &q(1.0), 2, 8, &mut acc[..1]);
    assert_eq!(few, Err(QuantError::Length));
    let shape = NhwcShape { batch: 2, image_size: 4, stride: 2, channels: 2 };
    let short_nhwc =
        global_average_pool_nhwc(kernel, &input, &mut output, &q(1.0), shape, &mut acc);
    assert_eq!(short_nhwc, Err(QuantError::Length));
    let wide = NhwcShape { batch: 1, image_size: 4, stride: 2, channels: 3 };
    let wide_nhwc = global_average_pool_nhwc(kernel, &input, &mut [0; 4], &q(1.0), wide, &mut acc);
    assert_eq!(wide_nhwc, Err(QuantError::Length));
    // An output shorter than the channels, and fewer sums than channels in channels-last.
    let narrow =
        global_average_pool_nchw(kernel, &input, &mut output[..1], &q(1.0), 2, 8, &mut acc);
    assert_eq!(narrow, Err(QuantError::Length));
    let two = NhwcShape { batch: 1, image_size: 4, stride: 2, channels: 2 };
    let few_nhwc =
        global_average_pool_nhwc(kernel, &input, &mut output, &q(1.0), two, &mut acc[..1]);
    assert_eq!(few_nhwc, Err(QuantError::Length));
    // An input shorter than the rows of the batch, with an output long enough.
    let rows = NhwcShape { batch: 2, image_size: 4, stride: 2, channels: 2 };
    let short_rows =
        global_average_pool_nhwc(kernel, &input[..15], &mut [0; 4], &q(1.0), rows, &mut acc);
    assert_eq!(short_rows, Err(QuantError::Length));
    // No image or no channel: nothing to write, even into empty buffers.
    let none = NhwcShape { batch: 0, image_size: 4, stride: 2, channels: 2 };
    let nothing = global_average_pool_nhwc::<u8>(kernel, &[], &mut [], &q(1.0), none, &mut acc);
    assert_eq!(nothing, Ok(()));
    let no_channel = NhwcShape { batch: 2, image_size: 4, stride: 2, channels: 0 };
    let empty =
        global_average_pool_nhwc(kernel, &[], &mut [0_u8; 0], &q(1.0), no_channel, &mut acc);
    assert_eq!(empty, Ok(()));
    assert_eq!(safe_padding_element_count(4, 10), Ok(10 + 63));
    assert_eq!(safe_padding_element_count(1, 0), Ok(255));
    assert_eq!(safe_padding_element_count(3, 10), Err(QuantError::ElementSize));
}

// ---------------------------------------------------------------------------------------------------------------------
// MlasConvDepthwise (qdwconv.cpp).

fn depthwise_case(
    kernel: FloatKernel,
    g: &mut Lcg,
    shape: (usize, usize, usize),
    signs: (bool, bool),
) {
    let (channels, kernel_size, outputs) = shape;
    let (input_signed, filter_signed) = signs;
    let ends = [0_u8, 0x7f, 0x80, 0xff];
    let byte = |g: &mut Lcg| {
        if g.next().is_multiple_of(3) { ends[g.next() as usize % 4] } else { g.next() as u8 }
    };
    let rows: Vec<Vec<u8>> =
        (0..outputs * kernel_size + 1).map(|_| (0..channels).map(|_| byte(g)).collect()).collect();
    let row_refs: Vec<&[u8]> = rows.iter().map(Vec::as_slice).collect();
    let filter: Vec<u8> = (0..channels * kernel_size).map(|_| byte(g)).collect();
    let input_zero_point = i32::from(byte(g));
    let filter_zero_point = i32::from(byte(g));
    let mut output = vec![0x1234_5678; channels * outputs + 3];
    let params = DepthwiseParams {
        input_zero_point,
        input_signed,
        filter_zero_point,
        filter_signed,
        channels,
        output_count: outputs,
        kernel_size,
    };
    conv_depthwise(kernel, &row_refs, &filter, &mut output, &params).expect("valid shape");
    let value = |b: u8, signed: bool| if signed { i32::from(b as i8) } else { i32::from(b) };
    let zx = value(input_zero_point as u8, input_signed);
    let zw = value(filter_zero_point as u8, filter_signed);
    for o in 0..outputs {
        for c in 0..channels {
            let sum = (0..kernel_size).fold(0_i32, |s, k| {
                let x = value(rows[o * kernel_size + k][c], input_signed) - zx;
                let w = value(filter[k * channels + c], filter_signed) - zw;
                s.wrapping_add(x * w)
            });
            assert_eq!(
                output[o * channels + c],
                sum,
                "{} {shape:?} {signs:?} at {o},{c}",
                kernel.name()
            );
        }
    }
    assert!(
        output[channels * outputs..].iter().all(|&v| v == 0x1234_5678),
        "{} wrote past",
        kernel.name()
    );
}

#[test]
fn depthwise_sums_exactly_with_every_sign_on_every_kernel() {
    let mut g = Lcg::new(25);
    let mut case = 0;
    for kernel in kernels() {
        for channels in [1, 7, 8, 9, 15, 16, 17, 24, 31, 32, 40] {
            for kernel_size in [1, 3, 9, 25] {
                for outputs in [1, 3] {
                    for signs in [(false, false), (false, true), (true, false), (true, true)] {
                        case += 1;
                        if runs(case, 59) {
                            depthwise_case(kernel, &mut g, (channels, kernel_size, outputs), signs);
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn depthwise_refuses_buffers_shorter_than_the_shape() {
    let kernel = FloatKernel::scalar();
    let row = [0_u8; 8];
    let rows: [&[u8]; 3] = [&row, &row, &row];
    let filter = [0_u8; 24];
    let mut output = [0; 16];
    let call = |rows: &[&[u8]], filter: &[u8], output: &mut [i32], channels| {
        let params = DepthwiseParams {
            input_zero_point: 0,
            input_signed: false,
            filter_zero_point: 0,
            filter_signed: true,
            channels,
            output_count: 2,
            kernel_size: 3,
        };
        conv_depthwise(kernel, rows, filter, output, &params)
    };
    // Two outputs of three rows need six rows.
    assert_eq!(call(&rows, &filter, &mut output, 8), Err(QuantError::Length));
    let six: [&[u8]; 6] = [&row; 6];
    assert_eq!(call(&six, &filter, &mut output, 8), Ok(()));
    // A row shorter than the channels.
    assert_eq!(call(&six, &[0; 27], &mut [0; 18], 9), Err(QuantError::Length));
    // A filter or an output shorter than the shape.
    assert_eq!(call(&six, &filter[..23], &mut output, 8), Err(QuantError::Length));
    assert_eq!(call(&six, &filter, &mut output[..15], 8), Err(QuantError::Length));
}

// ---------------------------------------------------------------------------------------------------------------------
// The `i8` weights turned into `u8` ones (the original's `Int8TensorProto2Uint8`).

#[test]
fn s8_weights_move_to_u8_when_a_value_leaves_minus_64_to_64() {
    // Every value within [-64, 64]: nothing to do unless forced.
    let small: Vec<i8> = (-64..=64).collect();
    assert_eq!(s8_weights_to_u8(&small, false), None);
    let forced = s8_weights_to_u8(&small, true).expect("forced");
    assert_eq!(forced.len(), small.len());
    assert!(small.iter().zip(&forced).all(|(&w, &u)| i32::from(u) == i32::from(w) + 128));
    // One value out of the range moves the whole tensor, each byte with its top bit flipped.
    for outside in [-65_i8, 65, -128, 127] {
        let weights = [0, 1, -1, outside, 64];
        let moved = s8_weights_to_u8(&weights, false).expect("out of range");
        assert_eq!(moved, weights.iter().map(|&w| (w as u8) ^ 0x80).collect::<Vec<_>>());
    }
    // A weight without zero point gets 128, the zero point of `i8` moved the same way.
    assert_eq!(S8_TO_U8_ZERO_POINT, 128);
    assert_eq!(s8_weights_to_u8(&[0], true), Some(vec![S8_TO_U8_ZERO_POINT]));
    assert_eq!(s8_weights_to_u8(&[], false), None);
}

// ---------------------------------------------------------------------------------------------------------------------
// Lengths.

#[test]
fn every_routine_refuses_buffers_of_the_wrong_length() {
    let kernel = FloatKernel::scalar();
    let p = QLinearParams::new(1.0, 0, 1.0, 0, 1.0, 0);
    assert_eq!(quantize_linear(kernel, &[0.0; 3], &mut [0_u8; 2], 1.0, 0), Err(QuantError::Length));
    assert_eq!(
        quantize_linear_int4(kernel, true, &[0.0; 3], &mut [0_u8; 1], 1.0, 0),
        Err(QuantError::Length)
    );
    assert_eq!(
        dequantize_linear(kernel, &[0_i8; 3], &mut [0.0; 4], 1.0, 0),
        Err(QuantError::Length)
    );
    assert_eq!(
        qlinear_add(kernel, &[0_u8; 3], &[0; 2], false, &p, &mut [0; 3]),
        Err(QuantError::Length)
    );
    assert_eq!(
        qlinear_add(kernel, &[0_u8; 3], &[0; 2], true, &p, &mut [0; 3]),
        Err(QuantError::Length)
    );
    assert_eq!(
        qlinear_mul(kernel, &[0_i8; 3], &[0; 3], false, &p, &mut [0; 2]),
        Err(QuantError::Length)
    );
    let per_tensor = Requant { bias: None, scale: RequantScale::PerTensor(1.0), zero_point: 0 };
    // Rows 1 and 2 of a matrix of two rows.
    let window = Window { start_m: 1, start_n: 0, count_m: 2, count_n: 2 };
    let past = requantize_output(kernel, &[0; 4], 2, &mut [0_u8; 4], 2, &per_tensor, window);
    assert_eq!(past, Err(QuantError::Length));
    // One scale for two columns, and one bias for two columns.
    let all = Window { start_m: 0, start_n: 0, count_m: 2, count_n: 2 };
    let one_scale = Requant { bias: None, scale: RequantScale::PerColumn(&[1.0]), zero_point: 0 };
    let columns = requantize_output(kernel, &[0; 4], 2, &mut [0_u8; 4], 2, &one_scale, all);
    assert_eq!(columns, Err(QuantError::Length));
    let one_bias = Requant { bias: Some(&[1]), scale: RequantScale::PerTensor(1.0), zero_point: 0 };
    let biases = requantize_output(kernel, &[0; 4], 2, &mut [0_u8; 4], 2, &one_bias, all);
    assert_eq!(biases, Err(QuantError::Length));
    // A leading dimension narrower than the window.
    let narrow = requantize_output(kernel, &[0; 4], 1, &mut [0_u8; 4], 2, &per_tensor, all);
    assert_eq!(narrow, Err(QuantError::Length));
    assert_eq!(requantize_output(kernel, &[0; 4], 2, &mut [0_u8; 4], 2, &per_tensor, all), Ok(()));
    // An output shorter than the window, with an input that holds it.
    let short_output = requantize_output(kernel, &[0; 4], 2, &mut [0_u8; 3], 2, &per_tensor, all);
    assert_eq!(short_output, Err(QuantError::Length));
}

#[test]
fn an_empty_window_writes_nothing_even_into_empty_buffers() {
    let per_tensor = Requant { bias: None, scale: RequantScale::PerTensor(1.0), zero_point: 0 };
    for kernel in kernels() {
        for window in [
            Window { start_m: 5, start_n: 0, count_m: 0, count_n: 3 },
            Window { start_m: 0, start_n: 9, count_m: 2, count_n: 0 },
        ] {
            let mut output = [7_u8; 0];
            let done = requantize_output(kernel, &[], 1, &mut output, 1, &per_tensor, window);
            assert_eq!(done, Ok(()), "{} {window:?}", kernel.name());
        }
    }
}

#[test]
fn a_sum_scaled_to_not_a_number_requantizes_to_the_low_end() {
    let nan = Requant { bias: None, scale: RequantScale::PerTensor(f32::NAN), zero_point: 10 };
    let window = Window { start_m: 0, start_n: 0, count_m: 1, count_n: 3 };
    let mut unsigned = [99_u8; 3];
    let mut signed = [99_i8; 3];
    let kernel = FloatKernel::scalar();
    requantize_output(kernel, &[1, -5, 0], 3, &mut unsigned, 3, &nan, window).expect("fits");
    requantize_output(kernel, &[1, -5, 0], 3, &mut signed, 3, &nan, window).expect("fits");
    assert_eq!(unsigned, [0; 3]);
    assert_eq!(signed, [-128; 3]);
}

// ---------------------------------------------------------------------------------------------------------------------
// MlasFindMinMaxElement (test_minmax.cpp).

/// Under Miri, every this many lengths of the original's loop run.
const MIRI_LENGTH_STRIDE: usize = 9;

#[test]
fn find_min_max_element_of_every_length_is_that_of_the_scalar_kernel() {
    // The original draws each length's buffer from -10 to 10 and compares with `std::minmax_element` within 1e-6;
    // the minimum and maximum of finite values are exact, so here every kernel gives the reference and the scalar
    // kernel's pair bit for bit. A buffer of n elements runs the four-vector loop, the one-vector loop and the tail.
    for n in (1..128).filter(|n| runs(n - 1, MIRI_LENGTH_STRIDE)) {
        let mut rng = Lcg::new(n);
        let input: Vec<f32> = (0..n).map(|_| rng.float(-10.0, 10.0)).collect();
        let min_ref = input.iter().copied().fold(f32::MAX, f32::min);
        let max_ref = input.iter().copied().fold(f32::MIN, f32::max);
        let scalar = find_min_max_element(FloatKernel::scalar(), &input);
        assert_eq!(scalar, (min_ref, max_ref), "scalar of {n}");
        for kernel in kernels() {
            let got = find_min_max_element(kernel, &input);
            assert_eq!(got.0.to_bits(), scalar.0.to_bits(), "{} minimum of {n}", kernel.name());
            assert_eq!(got.1.to_bits(), scalar.1.to_bits(), "{} maximum of {n}", kernel.name());
        }
    }
}

#[test]
fn find_min_max_element_of_an_empty_buffer_is_the_starting_pair() {
    for kernel in kernels() {
        assert_eq!(find_min_max_element(kernel, &[]), (f32::MAX, f32::MIN), "{}", kernel.name());
    }
}
