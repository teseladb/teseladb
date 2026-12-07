//! The tests of the quantized operators of the original's own domain (026 T265, FR-117, FR-128): QAttention,
//! QEmbedLayerNormalization, QGemm, the QLinear operators, MatMulInteger16, MatMulIntegerToFloat,
//! DynamicQuantizeMatMul, DynamicQuantizeLSTM and the domain's QuantizeLinear and DequantizeLinear. The original's tests
//! are translated one file each with its name. Before them are the quantization helpers its tests share, those of
//! `test/common/quantization_test_utils.h` and of `core/quantization/quantization.h` that they call.

use teseladb_infer::tensor::Element;

use crate::tests::support::RandomValueGenerator;

/// An 8-bit integer type of the quantized operators, with the conversions the original's tests make in C++.
pub(super) trait QuantType: Element + Default {
    /// `std::numeric_limits<T>::lowest()` as an `int`.
    const MIN_I32: i32;
    /// `std::numeric_limits<T>::max()` as an `int`.
    const MAX_I32: i32;
    /// The value as an `int`.
    fn to_i32(self) -> i32;
    /// The value saturated to the type's range.
    fn clamp_from_i32(v: i32) -> Self;
    /// `static_cast<T>(v)`: the low 8 bits of `v`.
    fn wrap_from_i32(v: i32) -> Self;
}

impl QuantType for u8 {
    const MIN_I32: i32 = 0;
    const MAX_I32: i32 = 255;
    fn to_i32(self) -> i32 {
        i32::from(self)
    }
    fn clamp_from_i32(v: i32) -> Self {
        v.clamp(Self::MIN_I32, Self::MAX_I32) as u8
    }
    fn wrap_from_i32(v: i32) -> Self {
        v as u8
    }
}

impl QuantType for i8 {
    const MIN_I32: i32 = -128;
    const MAX_I32: i32 = 127;
    fn to_i32(self) -> i32 {
        i32::from(self)
    }
    fn clamp_from_i32(v: i32) -> Self {
        v.clamp(Self::MIN_I32, Self::MAX_I32) as i8
    }
    fn wrap_from_i32(v: i32) -> Self {
        v as i8
    }
}

/// The original's `quantization::Params<T>`: a scale and a zero point.
#[derive(Clone, Copy, Debug)]
pub(super) struct QParams<T> {
    pub(super) scale: f32,
    pub(super) zero_point: T,
}

/// The original's `quantization::Quantize` of one value (`MlasQuantizeLinear`): `value / scale` rounded to nearest
/// even, plus the zero point, saturated.
pub(super) fn quantize_test_value<T: QuantType>(value: f32, params: QParams<T>) -> T {
    let v = (value / params.scale).round_ties_even() + params.zero_point.to_i32() as f32;
    T::clamp_from_i32(v.clamp(T::MIN_I32 as f32, T::MAX_I32 as f32) as i32)
}

/// The original's `QuantizeTestVector`.
pub(super) fn quantize_test_vector<T: QuantType>(data: &[f32], params: QParams<T>) -> Vec<T> {
    data.iter().map(|&v| quantize_test_value(v, params)).collect()
}

/// The original's `quantization::Dequantize`: `(value - zero_point) * scale`.
pub(super) fn dequantize<T: QuantType>(value: T, params: QParams<T>) -> f32 {
    (value.to_i32() - params.zero_point.to_i32()) as f32 * params.scale
}

/// The original's `GetQuantizationParameter<T, ReduceRange, Symmetric>` of `core/util/qmath.h`: the scale and zero
/// point of the range of `data` widened to hold zero; for int8, `reduce_range` narrows the range to [-64, 64] and
/// `symmetric` keeps the zero point at 0.
pub(super) fn quantization_parameter<T: QuantType>(
    data: &[f32],
    reduce_range: bool,
    symmetric: bool,
) -> (f32, T) {
    let min = data.iter().fold(f32::MAX, |acc, &v| if v < acc { v } else { acc }).min(0.0);
    let max = data.iter().fold(f32::MIN, |acc, &v| if acc < v { v } else { acc }).max(0.0);
    let (mut qmin, mut qmax) = (T::MIN_I32, T::MAX_I32);
    if T::MIN_I32 < 0 {
        if reduce_range {
            (qmin, qmax) = (-64, 64);
        }
        if symmetric {
            let max_value = max.max(-min);
            let scale = if max_value > 0.0 { max_value / qmax as f32 } else { 1.0 };
            return (scale, T::default());
        }
    }
    let scale = if max == min { 1.0 } else { (max - min) / (qmax - qmin) as f32 };
    let initial_zero_point = qmin as f32 - min / scale;
    let zero_point = initial_zero_point.clamp(qmin as f32, qmax as f32).round_ties_even();
    (scale, T::clamp_from_i32(zero_point as i32))
}

/// The original's `quantization::QuantizeLinear` (and `QuantizeLinearTestVector`): `data` quantized with the
/// parameters of its range.
pub(super) fn quantize_linear_params<T: QuantType>(data: &[f32]) -> (Vec<T>, QParams<T>) {
    let (scale, zero_point) = quantization_parameter::<T>(data, false, false);
    let params = QParams { scale, zero_point };
    (quantize_test_vector(data, params), params)
}

/// The original's `RandomValueGenerator::Uniform<T>` of integers: `count` values from `min` to `max - 1`
/// (`std::uniform_int_distribution(min, max - 1)`).
pub(super) fn uniform_int<T: QuantType>(
    random: &mut RandomValueGenerator,
    count: usize,
    min: i32,
    max: i32,
) -> Vec<T> {
    uniform_int_inclusive(random, count, min, max - 1).into_iter().map(T::clamp_from_i32).collect()
}

/// `std::uniform_int_distribution<int>(min, max)` over the generator's engine: `count` values from `min` to `max`.
pub(super) fn uniform_int_inclusive(
    random: &mut RandomValueGenerator,
    count: usize,
    min: i32,
    max: i32,
) -> Vec<i32> {
    let candidates: Vec<i32> = (min..=max).collect();
    random.discrete(count, &candidates)
}

use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::tests::support::OpTester;

/// A test of `op` of the original's own domain, at its only version.
fn contrib(op: &'static str) -> OpTester {
    OpTester::with_domain(op, 1, ONNX_DOMAIN_CONTRIB)
}

/// Adds a scale and a zero point, both weights of the graph when `constant` holds.
fn add_scale_zp<T: Element>(test: &mut OpTester, scale: f32, zero_point: T, constant: bool) {
    test.add_input_initializer::<f32>(&[], &[scale], constant);
    test.add_input_initializer::<T>(&[], &[zero_point], constant);
}

/// The QLinear operators of one 8-bit type, each on one element: X = 2 with scale 1 and zero point 0.
fn qlinear_kernels<T: QuantType>() {
    let two = T::clamp_from_i32(2);
    let zero = T::default();
    for (op, y) in [("QLinearAdd", 4), ("QLinearMul", 4)] {
        let mut test = contrib(op);
        test.add_input::<T>(&[1], &[two]);
        add_scale_zp(&mut test, 1.0, zero, false);
        test.add_input::<T>(&[1], &[two]);
        add_scale_zp(&mut test, 1.0, zero, false);
        add_scale_zp(&mut test, 1.0, zero, false);
        test.add_output::<T>(&[1], &[T::clamp_from_i32(y)]);
        test.run();
    }
    for (op, y) in [("QLinearLeakyRelu", 2), ("QLinearSigmoid", 1), ("QLinearSoftmax", 1)] {
        let mut test = contrib(op);
        if op == "QLinearSoftmax" {
            test.add_attribute_int("opset", 13);
        }
        test.add_input::<T>(&[1], &[two]);
        add_scale_zp(&mut test, 1.0, zero, false);
        add_scale_zp(&mut test, 1.0, zero, false);
        test.add_output::<T>(&[1], &[T::clamp_from_i32(y)]);
        test.run();
    }
    let mut test = contrib("QLinearConcat");
    test.add_attribute_int("axis", 0);
    add_scale_zp(&mut test, 1.0, zero, false);
    test.add_input::<T>(&[1], &[two]);
    add_scale_zp(&mut test, 1.0, zero, false);
    test.add_output::<T>(&[1], &[two]);
    test.run();
    let mut test = contrib("QLinearWhere");
    test.add_input::<bool>(&[1], &[true]);
    test.add_input::<T>(&[1], &[two]);
    add_scale_zp(&mut test, 1.0, zero, false);
    test.add_input::<T>(&[1], &[zero]);
    add_scale_zp(&mut test, 1.0, zero, false);
    add_scale_zp(&mut test, 1.0, zero, false);
    test.add_output::<T>(&[1], &[two]);
    test.run();
    for op in ["QLinearAveragePool", "QLinearGlobalAveragePool"] {
        let mut test = contrib(op);
        if op == "QLinearAveragePool" {
            test.add_attribute_ints("kernel_shape", &[1, 1]);
        }
        test.add_input::<T>(&[1, 1, 1, 1], &[two]);
        add_scale_zp(&mut test, 1.0, zero, false);
        add_scale_zp(&mut test, 1.0, zero, false);
        test.add_output::<T>(&[1, 1, 1, 1], &[two]);
        test.run();
    }
    let mut test = contrib("QLinearConv");
    test.add_input::<T>(&[1, 1, 1, 1], &[two]);
    add_scale_zp(&mut test, 1.0, zero, false);
    test.add_input::<T>(&[1, 1, 1, 1], &[two]);
    add_scale_zp(&mut test, 1.0, zero, false);
    add_scale_zp(&mut test, 1.0, zero, false);
    test.add_output::<T>(&[1, 1, 1, 1], &[T::clamp_from_i32(4)]);
    test.run();
    let mut test = contrib("QGemm");
    test.add_input::<T>(&[1, 1], &[two]);
    add_scale_zp(&mut test, 1.0, zero, false);
    test.add_input::<T>(&[1, 1], &[two]);
    add_scale_zp(&mut test, 1.0, zero, false);
    test.add_optional_input_edge::<i32>();
    test.add_optional_input_edge::<f32>();
    test.add_optional_input_edge::<T>();
    test.add_output::<f32>(&[1, 1], &[4.0]);
    test.run();
    let mut test = contrib("MatMulIntegerToFloat");
    test.add_input::<T>(&[1, 1], &[two]);
    test.add_input::<T>(&[1, 1], &[two]);
    test.add_input::<f32>(&[1], &[1.0]);
    test.add_input::<f32>(&[1], &[1.0]);
    test.add_output::<f32>(&[1, 1], &[4.0]);
    test.run();
}

/// QuantizeLinear and DequantizeLinear of the original's own domain for one integer type: 2.0 with scale 1 and zero
/// point 0 is 2.
fn quantize_kernels<T: Element>(two: T, zero: T, quantize: bool) {
    if quantize {
        let mut test = contrib("QuantizeLinear");
        test.add_input::<f32>(&[1], &[2.0]);
        test.add_input::<f32>(&[], &[1.0]);
        test.add_input::<T>(&[], &[zero]);
        test.add_output::<T>(&[1], &[two]);
        test.run();
    }
    let mut test = contrib("DequantizeLinear");
    test.add_input::<T>(&[1], &[two]);
    test.add_input::<f32>(&[], &[1.0]);
    test.add_input::<T>(&[], &[zero]);
    test.add_output::<f32>(&[1], &[2.0]);
    test.run();
}

#[test]
fn every_kernel_of_the_family_runs_for_each_type_it_registers() {
    qlinear_kernels::<u8>();
    qlinear_kernels::<i8>();
    quantize_kernels::<u8>(2, 0, true);
    quantize_kernels::<i8>(2, 0, true);
    quantize_kernels::<u16>(2, 0, true);
    quantize_kernels::<i16>(2, 0, true);
    quantize_kernels::<i32>(2, 0, false);
    let mut test = contrib("MatMulInteger16");
    test.add_input::<i16>(&[1, 1], &[2]);
    test.add_input::<i16>(&[1, 1], &[2]);
    test.add_output::<i32>(&[1, 1], &[4]);
    test.run();
}

/// A lookup-table operator (`qlinear_activations.cc`, `qlinear_softmax.cc`) gives the same output whether its scales
/// and zero points are weights, read when the kernel is built, or inputs read at each run; both are the plain
/// definition: dequantize, apply, quantize.
fn lookup_constant_and_dynamic<T: QuantType>(op: &'static str, f: fn(&[f32]) -> Vec<f32>) {
    let x: Vec<T> = (T::MIN_I32..=T::MAX_I32).map(T::clamp_from_i32).collect();
    let (x_params, y_params) = (
        QParams { scale: 0.05f32, zero_point: T::clamp_from_i32(3) },
        QParams { scale: 1.0f32 / 256.0, zero_point: T::clamp_from_i32(T::MIN_I32 + 1) },
    );
    let dequantized: Vec<f32> = x.iter().map(|&v| dequantize(v, x_params)).collect();
    let expected = quantize_test_vector(&f(&dequantized), y_params);
    for constant in [true, false] {
        let mut test = contrib(op);
        if op == "QLinearLeakyRelu" {
            test.add_attribute_float("alpha", 0.1);
        }
        if op == "QLinearSoftmax" {
            test.add_attribute_int("opset", 13);
            test.add_attribute_int("axis", -1);
        }
        test.add_input::<T>(&[1, x.len()], &x);
        add_scale_zp(&mut test, x_params.scale, x_params.zero_point, constant);
        add_scale_zp(&mut test, y_params.scale, y_params.zero_point, constant);
        test.add_output::<T>(&[1, x.len()], &expected);
        test.run();
    }
}

fn leaky_relu(x: &[f32]) -> Vec<f32> {
    x.iter().map(|&v| if v >= 0.0 { v } else { 0.1 * v }).collect()
}

fn sigmoid(x: &[f32]) -> Vec<f32> {
    x.iter().map(|&v| 1.0 / (1.0 + (-v).exp())).collect()
}

fn softmax(x: &[f32]) -> Vec<f32> {
    let max = x.iter().fold(f32::MIN, |a, &b| a.max(b));
    let exp: Vec<f64> = x.iter().map(|&v| f64::from(v - max).exp()).collect();
    let sum: f64 = exp.iter().sum();
    exp.iter().map(|&e| (e / sum) as f32).collect()
}

#[test]
fn lookup_tables_with_constant_and_dynamic_parameters_are_the_plain_definition() {
    lookup_constant_and_dynamic::<u8>("QLinearLeakyRelu", leaky_relu);
    lookup_constant_and_dynamic::<i8>("QLinearLeakyRelu", leaky_relu);
    lookup_constant_and_dynamic::<u8>("QLinearSigmoid", sigmoid);
    lookup_constant_and_dynamic::<i8>("QLinearSigmoid", sigmoid);
}

#[test]
fn qlinear_softmax_with_constant_and_dynamic_parameters_is_within_one_of_the_definition() {
    for constant in [true, false] {
        let x: Vec<u8> = (0..=255).collect();
        let x_params = QParams { scale: 0.05f32, zero_point: 128u8 };
        let y_params = QParams { scale: 1.0f32 / 256.0, zero_point: 0u8 };
        let dequantized: Vec<f32> = x.iter().map(|&v| dequantize(v, x_params)).collect();
        let expected = quantize_test_vector(&softmax(&dequantized), y_params);
        let mut test = contrib("QLinearSoftmax");
        test.add_attribute_int("opset", 13);
        test.add_attribute_int("axis", -1);
        test.add_input::<u8>(&[1, 256], &x);
        add_scale_zp(&mut test, x_params.scale, x_params.zero_point, constant);
        add_scale_zp(&mut test, y_params.scale, y_params.zero_point, constant);
        test.add_output::<u8>(&[1, 256], &expected);
        let outputs = test.outputs().unwrap_or_else(|e| panic!("QLinearSoftmax: {e}"));
        let got = outputs[0].as_slice::<u8>().expect("u8 output");
        for (i, (&have, &want)) in got.iter().zip(&expected).enumerate() {
            assert!(have.abs_diff(want) <= 1, "{i}: {have} against {want}");
        }
    }
}

/// QLinearWhere with every scale and zero point a weight (the original builds its lookup tables when the kernel is
/// built) and with none (it builds them at each run) gives the plain definition: the chosen element requantized.
#[test]
fn qlinear_where_with_constant_and_dynamic_parameters_is_the_plain_definition() {
    let x: Vec<u8> = (0..=255).collect();
    let y: Vec<u8> = (0..=255).rev().collect();
    let condition: Vec<bool> = (0..256).map(|i| i % 3 == 0).collect();
    let (xp, yp, zp) = (
        QParams { scale: 0.02f32, zero_point: 100u8 },
        QParams { scale: 0.05f32, zero_point: 30u8 },
        QParams { scale: 0.04f32, zero_point: 120u8 },
    );
    let expected: Vec<u8> = (0..256)
        .map(|i| {
            let v = if condition[i] { dequantize(x[i], xp) } else { dequantize(y[i], yp) };
            quantize_test_value(v, zp)
        })
        .collect();
    for constant in [true, false] {
        let mut test = contrib("QLinearWhere");
        test.add_input::<bool>(&[256], &condition);
        test.add_input::<u8>(&[256], &x);
        add_scale_zp(&mut test, xp.scale, xp.zero_point, constant);
        test.add_input::<u8>(&[256], &y);
        add_scale_zp(&mut test, yp.scale, yp.zero_point, constant);
        add_scale_zp(&mut test, zp.scale, zp.zero_point, constant);
        test.add_output::<u8>(&[256], &expected);
        test.run();
    }
}

mod dynamic_quantize_matmul;
mod dynamic_quantize_matmul_scales;
mod matmul_integer16;
mod matmul_integer_to_float;
mod qembed_layer_norm_op;
mod qembed_layer_norm_refusals;
mod qlinear_binary_op;
mod qlinear_concat;
mod qlinear_concat_paths;
mod qlinear_global_average_pool;
mod qlinear_lookup_table;
mod qlinear_lookup_threads;
mod qlinear_pool;
mod qlinear_pool_refusals;
mod qlinear_softmax_paths;
mod qlinear_where;
mod qlinear_where_paths;
mod quant_gemm;
mod quant_gemm_edges;
mod quantize_attention_edges;
mod quantize_attention_op;
mod quantize_lstm_edges;
mod quantize_lstm_op;
mod quantize_ops;
