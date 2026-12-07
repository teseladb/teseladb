// Origin: 65b048c156f659c5ad09f6deebd6f01313f47716a9d1b70261e39f3d049660ab
//! The original's tests of `test/providers/cpu/nn/qlinearconv_op_test.cc`, translated (026 FR-117, FR-128): each test
//! keeps its name, opset, data
//! and expected values.

use teseladb_infer::tensor::Element;

use crate::tests::miri_sample::both;
use crate::tests::support::{OpTester, RandomValueGenerator, dims};

/// The height and width of the input of the original's 15 × 11 tests of many channels; under Miri, where those ran for
/// hours, 4 × 3, which still has a padded border and an inside. A native run checks both.
fn spatial_15_11() -> Vec<(i64, i64)> {
    both((15, 11), (4, 3))
}

/// An element type of the original's QLinearConv tester: its range and its value as an integer.
trait QLinearType: Element + Copy {
    const MIN: i32;
    const MAX: i32;
    fn from_i32(v: i32) -> Self;
    fn to_i32(self) -> i32;
}

macro_rules! q_linear_type {
    ($($t:ty),*) => {$(
        impl QLinearType for $t {
            const MIN: i32 = <$t>::MIN as i32;
            const MAX: i32 = <$t>::MAX as i32;
            fn from_i32(v: i32) -> Self {
                <$t>::try_from(v).expect("a value in the range of the type")
            }
            fn to_i32(self) -> i32 {
                i32::from(self)
            }
        }
    )*};
}

q_linear_type!(u8, i8);

/// The channel counts of a sweep of the original: every one, or under Miri the first, the rest being left to the
/// native runs.
fn miri_sweep(channels: &[i64]) -> Vec<i64> {
    if cfg!(miri) { channels[..1].to_vec() } else { channels.to_vec() }
}

/// The original's `QuantizedTensor` of the fixed QLinearConv tests: values of `u8` with their scale and zero point.
struct QuantizedTensor {
    quantized: Vec<u8>,
    scale: f32,
    zero_point: u8,
}

impl QuantizedTensor {
    /// Floats quantized over their range widened to hold zero, as the original computes its scale, zero point and
    /// values in floats.
    fn from_floats(data: &[f32]) -> QuantizedTensor {
        let min = data.iter().copied().fold(f32::INFINITY, f32::min).min(0.0);
        let max = data.iter().copied().fold(f32::NEG_INFINITY, f32::max).max(0.0);
        let qmin = f32::from(u8::MIN);
        let qmax = f32::from(u8::MAX);
        let scale = (max - min) / (qmax - qmin);
        let initial_zero_point = qmin - min / scale;
        let zero_point = qmax.min(initial_zero_point).max(qmin).round() as u8;
        let quantized = data
            .iter()
            .map(|&v| qmax.min((v / scale).round() + f32::from(zero_point)).max(qmin) as u8)
            .collect();
        QuantizedTensor { quantized, scale, zero_point }
    }

    /// Values already quantized.
    fn new(quantized: Vec<u8>, scale: f32, zero_point: u8) -> QuantizedTensor {
        QuantizedTensor { quantized, scale, zero_point }
    }
}

/// The original's `QuantizedBiasTensor`: a bias of `i32` with its scale.
struct QuantizedBiasTensor {
    quantized: Vec<i32>,
}

impl QuantizedBiasTensor {
    fn new(quantized: Vec<i32>, _scale: f32) -> QuantizedBiasTensor {
        QuantizedBiasTensor { quantized }
    }
}

/// The original's `TestQLinearConvOp`: the inputs of a QLinearConv node, its scales and zero points weights of the
/// graph when `all_input_initializer_except_x` holds, and its expected output.
#[allow(clippy::too_many_arguments)]
fn test_q_linear_conv_op(
    test: &mut OpTester,
    x: &QuantizedTensor,
    x_shape: &[usize],
    w: &QuantizedTensor,
    w_shape: &[usize],
    b: Option<&QuantizedBiasTensor>,
    y: &QuantizedTensor,
    y_shape: &[usize],
    all_input_initializer_except_x: bool,
) {
    let init = all_input_initializer_except_x;
    test.add_input::<u8>(x_shape, &x.quantized);
    test.add_input_initializer::<f32>(&[], &[x.scale], init);
    test.add_input_initializer::<u8>(&[], &[x.zero_point], init);
    test.add_input_initializer::<u8>(w_shape, &w.quantized, init);
    test.add_input_initializer::<f32>(&[], &[w.scale], init);
    test.add_input_initializer::<u8>(&[], &[w.zero_point], init);
    test.add_input_initializer::<f32>(&[], &[y.scale], init);
    test.add_input_initializer::<u8>(&[], &[y.zero_point], init);
    if let Some(b) = b {
        test.add_input_initializer::<i32>(&[b.quantized.len()], &b.quantized, init);
    }
    test.add_output::<u8>(y_shape, &y.quantized);
    test.run();
}

/// A tensor of the original's QLinearConv tester: values, shape, scales and zero points.
struct TesterTensor<T> {
    data: Vec<T>,
    shape: Vec<i64>,
    scale: Vec<f32>,
    zero_point: T,
    /// Zero points per output channel, empty when `zero_point` holds for all.
    zero_points: Vec<T>,
}

impl<T: QLinearType> TesterTensor<T> {
    fn empty() -> TesterTensor<T> {
        TesterTensor {
            data: Vec::new(),
            shape: Vec::new(),
            scale: Vec::new(),
            zero_point: T::from_i32(0),
            zero_points: Vec::new(),
        }
    }
}

/// The original's `QLinearConvOpTester`: random inputs, weights and bias from a fixed seed, the expected output
/// computed directly from the definition of the operator, and a run of QLinearConv with them, with its scales and
/// zero points as inputs and then as weights of the graph.
struct QLinearConvOpTester<A: QLinearType, F: QLinearType> {
    generator: RandomValueGenerator,
    x: TesterTensor<A>,
    w: TesterTensor<F>,
    b: Vec<i32>,
    pads: Vec<i64>,
    strides: Vec<i64>,
    dilations: Vec<i64>,
    groups: i64,
    output_scale: f32,
    output_zero_point: A,
}

/// The original's `NextPosition`: the next index of `shape` counting from the last axis, false after the last one.
fn next_position(shape: &[i64], dims: &mut [i64]) -> bool {
    for d in (0..shape.len()).rev() {
        if dims[d] == shape[d] - 1 {
            dims[d] = 0;
        } else {
            dims[d] += 1;
            return true;
        }
    }
    false
}

impl<A: QLinearType, F: QLinearType> QLinearConvOpTester<A, F> {
    fn new() -> Self {
        QLinearConvOpTester {
            generator: RandomValueGenerator::new(1234),
            x: TesterTensor::empty(),
            w: TesterTensor::empty(),
            b: Vec::new(),
            pads: Vec::new(),
            strides: Vec::new(),
            dilations: Vec::new(),
            groups: 0,
            output_scale: 1.0,
            output_zero_point: A::from_i32(0),
        }
    }

    fn random<T: QLinearType>(&mut self, shape: &[i64], min: i32, max: i32) -> Vec<T> {
        let count = shape.iter().product::<i64>() as usize;
        let candidates: Vec<i32> = (min..=max).collect();
        self.generator.discrete(count, &candidates).into_iter().map(T::from_i32).collect()
    }

    fn generate_random_input(&mut self, shape: &[i64], scale: f32, zero_point: i32) {
        let data = self.random::<A>(shape, A::MIN, A::MAX);
        self.x = TesterTensor {
            data,
            shape: shape.to_vec(),
            scale: vec![scale],
            zero_point: A::from_i32(zero_point),
            zero_points: Vec::new(),
        };
    }

    fn generate_random_weights(&mut self, shape: &[i64], scale: f32, zero_point: i32) {
        let (min, max) = if F::MIN < 0 { (-63, 63) } else { (0, 255) };
        let data = self.random::<F>(shape, min, max);
        self.w = TesterTensor {
            data,
            shape: shape.to_vec(),
            scale: vec![scale],
            zero_point: F::from_i32(zero_point),
            zero_points: Vec::new(),
        };
    }

    fn set_weight_scales(&mut self, scales: &[f32]) {
        self.w.scale = scales.to_vec();
    }

    fn set_weight_zero_points(&mut self, zero_points: &[F]) {
        self.w.zero_points = zero_points.to_vec();
    }

    fn generate_random_bias(&mut self) {
        let output_channels = self.w.shape[0] as usize;
        let candidates: Vec<i32> = (-423..=423).collect();
        self.b = self.generator.discrete(output_channels, &candidates);
    }

    fn set_pads(&mut self, pads: &[i64]) {
        self.pads = pads.to_vec();
    }

    fn set_strides(&mut self, strides: &[i64]) {
        self.strides = strides.to_vec();
    }

    fn set_dilations(&mut self, dilations: &[i64]) {
        self.dilations = dilations.to_vec();
    }

    fn set_groups(&mut self, groups: i64) {
        self.groups = groups;
    }

    fn set_output_scale_and_zero_point(&mut self, output_scale: f32, output_zero_point: i32) {
        self.output_scale = output_scale;
        self.output_zero_point = A::from_i32(output_zero_point);
    }

    /// The original's `RequantizeOutput`: the sum scaled, clamped to the range of `A` less the zero point, rounded
    /// half to even and moved by the zero point.
    fn requantize_output(&self, sum: i32, scale: f32) -> A {
        let zero_point = self.output_zero_point.to_i32();
        let min_value = (A::MIN - zero_point) as f32;
        let max_value = (A::MAX - zero_point) as f32;
        let f = (sum as f32 * scale).min(max_value).max(min_value);
        A::from_i32((f.round_ties_even() + zero_point as f32) as i32)
    }

    /// The original's `ComputeExpectedOutput`: the output's shape and values from the definition of QLinearConv.
    fn compute_expected_output(&self) -> (Vec<A>, Vec<i64>) {
        let kernel_rank = self.w.shape.len() - 2;
        let batch_count = self.x.shape[0];
        let output_channels = self.w.shape[0];
        let group_count = self.groups.max(1);
        let group_input_channels = self.w.shape[1];
        let group_output_channels = output_channels / group_count;
        let input_shape = &self.x.shape[2..];
        let kernel_shape = &self.w.shape[2..];
        let pads = if self.pads.is_empty() { vec![0; kernel_rank * 2] } else { self.pads.clone() };
        let dilations =
            if self.dilations.is_empty() { vec![1; kernel_rank] } else { self.dilations.clone() };
        let strides =
            if self.strides.is_empty() { vec![1; kernel_rank] } else { self.strides.clone() };
        let mut y_shape = vec![batch_count, output_channels];
        for n in 0..kernel_rank {
            y_shape.push(
                ((input_shape[n] + pads[n] + pads[kernel_rank + n])
                    - (dilations[n] * (kernel_shape[n] - 1) + 1))
                    / strides[n]
                    + 1,
            );
        }
        let output_shape = y_shape[2..].to_vec();
        let input_image_size: i64 = input_shape.iter().product();
        let kernel_size: i64 = kernel_shape.iter().product();
        let x_zero_point = self.x.zero_point.to_i32();
        let mut y_data = Vec::with_capacity(y_shape.iter().product::<i64>() as usize);
        let mut x_base = 0usize;
        for _batch in 0..batch_count {
            let mut weight_group = 0usize;
            for group in 0..group_count {
                let mut weight_row = weight_group;
                for oc in 0..group_output_channels {
                    let channel_index = (group * group_output_channels + oc) as usize;
                    let bias = if self.b.is_empty() { 0 } else { self.b[channel_index] };
                    let weight_scale =
                        self.w.scale[if self.w.scale.len() == 1 { 0 } else { channel_index }];
                    let requantize_scale = (self.x.scale[0] * weight_scale) / self.output_scale;
                    let w_zero_point = if self.w.zero_points.is_empty() {
                        self.w.zero_point.to_i32()
                    } else {
                        self.w.zero_points[channel_index].to_i32()
                    };
                    let mut d_output = vec![0i64; kernel_rank];
                    let mut d_kernel = vec![0i64; kernel_rank];
                    loop {
                        let mut sum = bias;
                        let mut input_image = x_base;
                        let mut weight_data = weight_row;
                        for _ic in 0..group_input_channels {
                            loop {
                                let mut input_offset = 0i64;
                                let mut is_padding = false;
                                for axis in 0..kernel_rank {
                                    let input_dim = d_kernel[axis] * dilations[axis]
                                        + d_output[axis] * strides[axis]
                                        - pads[axis];
                                    is_padding |= !(0..input_shape[axis]).contains(&input_dim);
                                    input_offset = input_offset * input_shape[axis] + input_dim;
                                }
                                let w_value = self.w.data[weight_data].to_i32() - w_zero_point;
                                weight_data += 1;
                                if !is_padding {
                                    let x_value = self.x.data[input_image + input_offset as usize]
                                        .to_i32()
                                        - x_zero_point;
                                    sum += x_value * w_value;
                                }
                                if !next_position(kernel_shape, &mut d_kernel) {
                                    break;
                                }
                            }
                            input_image += input_image_size as usize;
                        }
                        y_data.push(self.requantize_output(sum, requantize_scale));
                        if !next_position(&output_shape, &mut d_output) {
                            break;
                        }
                    }
                    weight_row += (group_input_channels * kernel_size) as usize;
                }
                x_base += (group_input_channels * input_image_size) as usize;
                weight_group +=
                    (group_output_channels * group_input_channels * kernel_size) as usize;
            }
        }
        (y_data, y_shape)
    }

    fn run_with(&self, all_input_initializer_except_x: bool) {
        let init = all_input_initializer_except_x;
        let mut test = OpTester::with_opset("QLinearConv", 10);
        let (y_data, y_shape) = self.compute_expected_output();
        test.add_input::<A>(&dims(&self.x.shape), &self.x.data);
        test.add_input_initializer::<f32>(&[], &self.x.scale, init);
        test.add_input_initializer::<A>(&[], &[self.x.zero_point], init);
        test.add_input_initializer::<F>(&dims(&self.w.shape), &self.w.data, init);
        test.add_input_initializer::<f32>(&[self.w.scale.len()], &self.w.scale, init);
        if self.w.zero_points.is_empty() {
            test.add_input_initializer::<F>(&[], &[self.w.zero_point], init);
        } else {
            test.add_input_initializer::<F>(&[self.w.zero_points.len()], &self.w.zero_points, init);
        }
        test.add_input_initializer::<f32>(&[], &[self.output_scale], init);
        test.add_input_initializer::<A>(&[], &[self.output_zero_point], init);
        if !self.b.is_empty() {
            test.add_input_initializer::<i32>(&[self.b.len()], &self.b, init);
        }
        test.add_output::<A>(&dims(&y_shape), &y_data);
        if !self.pads.is_empty() {
            test.add_attribute_ints("pads", &self.pads);
        }
        if !self.strides.is_empty() {
            test.add_attribute_ints("strides", &self.strides);
        }
        if !self.dilations.is_empty() {
            test.add_attribute_ints("dilations", &self.dilations);
        }
        if self.groups > 0 {
            test.add_attribute_int("group", self.groups);
        }
        test.run();
    }

    fn run(&self) {
        for all_input_initializer_except_x in [false, true] {
            self.run_with(all_input_initializer_except_x);
        }
    }
}

// QLinearConvTest.Conv2D_U8U8_InvalidWeightZeroPointSize
#[test]
fn conv2_d_u8_u8_invalid_weight_zero_point_size() {
    let mut test = OpTester::with_opset("QLinearConv", 10);
    let x_data: Vec<u8> = vec![128; 18];
    let w_data: Vec<u8> = vec![128; 8];
    test.add_input::<u8>(&[1, 2, 3, 3], &x_data);
    test.add_input_initializer::<f32>(&[], &[0.1], true);
    test.add_input_initializer::<u8>(&[], &[128], true);
    test.add_input_initializer::<u8>(&[4, 2, 1, 1], &w_data, true);
    test.add_input_initializer::<f32>(&[4], &[0.1, 0.1, 0.1, 0.1], true);
    test.add_input_initializer::<u8>(&[2], &[128, 130], true);
    test.add_input_initializer::<f32>(&[], &[0.5], true);
    test.add_input_initializer::<u8>(&[], &[128], true);
    test.add_output::<u8>(&[1, 4, 3, 3], &[128; 36]);
    test.run_expect_failure("filter zero point shape invalid");
}

// QLinearConvTest.Conv2D_U8U8_InvalidBiasSize
#[test]
fn conv2_d_u8_u8_invalid_bias_size() {
    let mut test = OpTester::with_opset("QLinearConv", 10);
    let x_data: Vec<u8> = vec![128; 18];
    let w_data: Vec<u8> = vec![128; 8];
    test.add_input::<u8>(&[1, 2, 3, 3], &x_data);
    test.add_input_initializer::<f32>(&[], &[0.1], true);
    test.add_input_initializer::<u8>(&[], &[128], true);
    test.add_input_initializer::<u8>(&[4, 2, 1, 1], &w_data, true);
    test.add_input_initializer::<f32>(&[4], &[0.1, 0.1, 0.1, 0.1], true);
    test.add_input_initializer::<u8>(&[], &[128], true);
    test.add_input_initializer::<f32>(&[], &[0.5], true);
    test.add_input_initializer::<u8>(&[], &[128], true);
    test.add_input_initializer::<i32>(&[1], &[7], true);
    test.add_output::<u8>(&[1, 4, 3, 3], &[128; 36]);
    test.run_expect_failure("bias shape invalid");
}

// QLinearConvTest.Conv2D_U8S8_InvalidConstantBiasSize
#[test]
fn conv2_d_u8_s8_invalid_constant_bias_size() {
    let mut test = OpTester::with_opset("QLinearConv", 10);
    test.add_input::<u8>(&[1, 4, 3, 3], &[1; 36]);
    test.add_input_initializer::<f32>(&[], &[1.0], true);
    test.add_input_initializer::<u8>(&[], &[0], true);
    test.add_input_initializer::<i8>(&[4, 4, 3, 3], &[0; 144], true);
    test.add_input_initializer::<f32>(&[4], &[1.0, 1.0, 1.0, 1.0], true);
    test.add_input_initializer::<i8>(&[], &[0], true);
    test.add_input_initializer::<f32>(&[], &[1.0], true);
    test.add_input_initializer::<u8>(&[], &[0], true);
    test.add_input_initializer::<i32>(&[1], &[1], true);
    test.add_output::<u8>(&[1, 4, 1, 1], &[0, 0, 0, 0]);
    test.run_expect_failure("bias shape invalid");
}

// QLinearConvTest.Conv2D_U8S8_RuntimeBiasPreservedWhenSymmetricWeights
#[test]
fn conv2_d_u8_s8_runtime_bias_preserved_when_symmetric_weights() {
    let mut test = OpTester::with_opset("QLinearConv", 10);
    test.add_input::<u8>(&[1, 4, 3, 3], &[1; 36]);
    test.add_input_initializer::<f32>(&[], &[1.0], true);
    test.add_input_initializer::<u8>(&[], &[0], true);
    test.add_input_initializer::<i8>(&[4, 4, 3, 3], &[0; 144], true);
    test.add_input_initializer::<f32>(&[4], &[1.0, 1.0, 1.0, 1.0], true);
    test.add_input_initializer::<i8>(&[], &[0], true);
    test.add_input_initializer::<f32>(&[], &[1.0], true);
    test.add_input_initializer::<u8>(&[], &[0], true);
    test.add_input::<i32>(&[4], &[1, 2, 3, 4]);
    test.add_output::<u8>(&[1, 4, 1, 1], &[1, 2, 3, 4]);
    test.run();
}

fn run_conv2_d_test(all_input_initializer_except_x: bool) {
    let x = QuantizedTensor::from_floats(&[
        0.45246148,
        0.15498269,
        0.11199361,
        -0.39421093,
        0.2626859,
        0.13414544,
        -0.27184486,
        -0.43028733,
        -0.26825494,
        0.3893144,
        -0.13631997,
        -0.009590477,
        -0.48771554,
        -0.25256503,
        -0.28128976,
        0.40432018,
        0.07795024,
        0.32698178,
        0.13114393,
        -0.44164258,
        0.124469995,
        0.36739975,
        0.1698916,
        0.20087445,
        0.23339951,
        0.3861373,
        0.111172974,
        0.3877098,
        0.2081275,
        -0.3429794,
        -0.029246658,
        -0.20483524,
        -0.19244328,
        -0.11104947,
        -0.3283049,
        -0.018006772,
        0.36189467,
        -0.40949053,
        -0.18248388,
        -0.33494538,
        -0.3409108,
        0.00649786,
        0.45375645,
        0.08006561,
        -0.1478875,
        0.034442365,
        -0.33322954,
        0.060492396,
        0.42619407,
    ]);
    let w = QuantizedTensor::from_floats(&[-0.44062617]);
    let y = QuantizedTensor::from_floats(&[
        -0.19936638,
        -0.06828943,
        -0.049347315,
        0.17369966,
        -0.11574628,
        -0.059107993,
        0.11978196,
        0.18959586,
        0.118200146,
        -0.17154212,
        0.060066145,
        0.004225815,
        0.21490024,
        0.11128676,
        0.12394363,
        -0.17815405,
        -0.034346916,
        -0.14407673,
        -0.057785448,
        0.19459929,
        -0.054844737,
        -0.16188595,
        -0.07485868,
        -0.08851054,
        -0.102841936,
        -0.1701422,
        -0.048985723,
        -0.17083508,
        -0.091706425,
        0.1511257,
        0.012886843,
        0.09025577,
        0.08479555,
        0.048931304,
        0.14465973,
        0.007934255,
        -0.15946026,
        0.18043225,
        0.08040717,
        0.1475857,
        0.15021423,
        -0.0028631273,
        -0.19993697,
        -0.035279002,
        0.065163106,
        -0.015176208,
        0.14682966,
        -0.026654534,
        -0.18779226,
    ]);
    let mut test = OpTester::with_opset("QLinearConv", 10);
    test_q_linear_conv_op(
        &mut test,
        &x,
        &[1, 1, 7, 7],
        &w,
        &[1, 1, 1, 1],
        None,
        &y,
        &[1, 1, 7, 7],
        all_input_initializer_except_x,
    );
}

fn run_conv2_d_with_bias_test(all_input_initializer_except_x: bool) {
    let x = QuantizedTensor::new(
        vec![
            6, 81, 214, 151, 234, 42, 50, 89, 30, 91, 125, 141, 52, 31, 58, 224, 84, 251, 67, 137,
            223, 119, 79, 220, 249, 75, 131, 246, 113, 56, 54, 197, 110, 142, 126, 171, 53, 228,
            240, 83, 229, 218, 185, 9, 80, 116, 176, 193, 175, 253,
        ],
        0.01,
        135,
    );
    let w = QuantizedTensor::new(
        vec![
            234, 229, 13, 187, 98, 161, 246, 188, 252, 107, 49, 72, 53, 212, 175, 47, 21, 14, 86,
            230, 16, 177, 82, 166, 75, 220, 169, 119, 34, 205, 27, 9, 44, 74, 40, 8, 28, 139, 240,
            106, 63, 2, 255, 156, 128, 222, 73, 51, 66, 48, 81, 247, 180, 91, 206, 239, 190, 146,
            227, 235, 10, 130, 95, 232, 121, 133, 231, 162, 108, 105, 254, 143,
        ],
        0.15,
        110,
    );
    let b = QuantizedBiasTensor::new(vec![-1123, 3212, 1723, -621], x.scale * w.scale);
    let y = QuantizedTensor::new(
        vec![
            67, 81, 66, 75, 71, 101, 20, 8, 44, 94, 83, 73, 133, 125, 54, 144, 165, 56, 53, 88,
            130, 118, 170, 168, 140, 109, 103, 80, 122, 142, 129, 100, 39, 61, 141, 133, 59, 155,
            68, 129, 74, 132, 83, 143, 146, 152, 81, 127, 82, 112, 131, 64, 82, 68, 93, 149, 146,
            137, 201, 118, 112, 183, 171, 144, 85, 122, 86, 63, 163, 245, 95, 152, 126, 80, 82, 49,
            136, 160, 187, 147, 29, 20, 135, 174, 126, 124, 36, 56, 0, 83, 134, 171, 119, 109, 85,
            155, 157, 167, 194, 130,
        ],
        0.75,
        121,
    );
    let mut test = OpTester::with_opset("QLinearConv", 10);
    test.add_attribute_ints("pads", &[1, 1, 1, 1]);
    test_q_linear_conv_op(
        &mut test,
        &x,
        &[1, 2, 5, 5],
        &w,
        &[4, 2, 3, 3],
        Some(&b),
        &y,
        &[1, 4, 5, 5],
        all_input_initializer_except_x,
    );
}

fn test_q_linear_conv2d_depthwise_kernelsize<A: QLinearType, F: QLinearType>() {
    for channels in miri_sweep(&[16, 64]) {
        for kd in [(3, 3), (1, 9), (5, 5)] {
            for with_bias in [0, 1] {
                let mut test = QLinearConvOpTester::<A, F>::new();
                test.generate_random_input(&[1, channels, 17, 17], 0.03, 12);
                test.generate_random_weights(&[channels, 1, kd.0, kd.1], 0.1, 0);
                if with_bias != 0 {
                    test.generate_random_bias();
                }
                test.set_pads(&[0, 1, 0, 1]);
                test.set_groups(channels);
                test.set_output_scale_and_zero_point(0.76, 88);
                test.run();
            }
        }
    }
}

fn test_q_linear_conv2d_depthwise_kernelsize_per_channel<A: QLinearType, F: QLinearType>() {
    // Under Miri, where 37 × 37 ran for hours, 24 × 6: the 25 × 1 kernel still fits the padded height and the 5 × 5
    // one the width. A native run checks both.
    for ((h, w), channels) in both((37, 37), (24, 6))
        .into_iter()
        .flat_map(|hw| miri_sweep(&[32, 96]).into_iter().map(move |c| (hw, c)).collect::<Vec<_>>())
    {
        for kd in [(3, 3), (5, 5), (25, 1)] {
            for with_bias in [0, 1] {
                let mut test = QLinearConvOpTester::<A, F>::new();
                test.generate_random_input(&[1, channels, h, w], 0.03, 12);
                test.generate_random_weights(&[channels, 1, kd.0, kd.1], 0.1, 0);
                let mut weight_scales: Vec<f32> = Vec::new();
                for i in 0..channels {
                    weight_scales.push(0.1 + (i as f32) * 0.002);
                }
                test.set_weight_scales(&weight_scales);
                if with_bias != 0 {
                    test.generate_random_bias();
                }
                test.set_pads(&[1, 0, 1, 0]);
                test.set_groups(channels);
                test.set_output_scale_and_zero_point(0.76, 88);
                test.run();
            }
        }
    }
}

// QLinearConvTest.Conv2DTest
#[test]
fn conv2_d_test() {
    run_conv2_d_test(false);
}

// QLinearConvTest.Conv2DTestAllInputInitializerExceptX
#[test]
fn conv2_d_test_all_input_initializer_except_x() {
    run_conv2_d_test(true);
}

// QLinearConvTest.Conv3DTest
#[test]
fn conv3_d_test() {
    let x = QuantizedTensor::from_floats(&[
        0.010772407,
        -0.43806642,
        0.45539153,
        -0.2865725,
        0.45676887,
        -0.03205073,
        0.42294002,
        -0.1873087,
        -0.45851585,
        0.04205495,
        -0.13332295,
        -0.2537443,
        -0.23845628,
        0.12214112,
        -0.17781577,
        0.18918455,
        0.37962496,
        -0.033982307,
        0.12737131,
        -0.04028496,
        0.4642703,
        -0.22687292,
        0.17398334,
        -0.30140463,
        -0.4043419,
        -0.33206478,
        0.046553016,
        -0.49479067,
        0.07551575,
        0.11730254,
        0.4704312,
        0.48247373,
        -0.37734976,
        -0.056491584,
        -0.10790631,
        0.043476224,
        0.24469024,
        -0.4100032,
        0.061622262,
        0.2296961,
        0.27883387,
        0.08150351,
        0.2453773,
        0.0825097,
        -0.14718142,
        -0.43011275,
        0.027180076,
        0.3605625,
        0.24954385,
        -0.22505927,
        -0.36272895,
        -0.47674263,
        0.112752974,
        0.49773407,
        0.26863652,
        0.025525272,
        -0.303787,
        0.41126758,
        0.36149073,
        0.008834064,
        -0.07959524,
        0.36013234,
        0.17322391,
        -0.012007326,
    ]);
    let w = QuantizedTensor::from_floats(&[0.32824618]);
    let y = QuantizedTensor::from_floats(&[
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0035360013,
        0.14948052,
        0.0,
        0.0,
        -0.15050608,
        -0.04376275,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        -0.123863615,
        -0.035419833,
        0.0,
        0.0,
        0.09152615,
        0.08054416,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
    ]);
    let mut test = OpTester::with_opset("QLinearConv", 10);
    test.add_attribute_ints("pads", &[2, 2, 2, 2, 2, 2]);
    test.add_attribute_ints("strides", &[2, 2, 2]);
    test_q_linear_conv_op(
        &mut test,
        &x,
        &[1, 1, 4, 4, 4],
        &w,
        &[1, 1, 1, 1, 1],
        None,
        &y,
        &[1, 1, 4, 4, 4],
        false,
    );
}

// QLinearConvTest.WithBias_2D
#[test]
fn with_bias_2_d() {
    run_conv2_d_with_bias_test(false);
}

// QLinearConvTest.WithBias_2D_AllInputInitializerExceptX
#[test]
fn with_bias_2_d_all_input_initializer_except_x() {
    run_conv2_d_with_bias_test(true);
}

// QLinearConvTest.WithGroup_2D
#[test]
fn with_group_2_d() {
    let x = QuantizedTensor::new(
        vec![
            98, 166, 219, 195, 46, 97, 27, 211, 239, 1, 28, 208, 143, 144, 215, 252, 79, 5, 154,
            56, 122, 191, 94, 25, 221, 48, 37, 182, 68, 245, 210, 206, 183, 22, 163, 104, 242, 112,
            161, 66, 181, 235, 117, 75, 236, 61, 115, 36, 120, 253, 165, 214, 159, 132, 11, 201,
            30, 249, 89, 171, 186, 67, 225, 197, 135, 142, 241, 169, 170, 164, 178, 58, 50, 51,
            200, 43, 199, 126, 222, 123, 227, 42, 3, 21, 124, 220, 24, 47, 63, 110,
        ],
        0.01,
        135,
    );
    let w = QuantizedTensor::new(
        vec![
            220, 111, 73, 254, 235, 151, 6, 156, 129, 204, 234, 198, 44, 89, 202, 82, 118, 189, 71,
            120, 123, 121, 110, 83, 173, 248, 108, 229, 124, 68, 85, 239, 133, 213, 112, 122, 170,
            231, 225, 195, 192, 9, 232, 97, 160, 227, 67, 137,
        ],
        0.15,
        110,
    );
    let b = QuantizedBiasTensor::new(vec![-1853, 598, -17854, 14592, 42, -366], x.scale * w.scale);
    let y = QuantizedTensor::new(
        vec![
            113, 128, 70, 64, 125, 162, 80, 189, 112, 147, 121, 111, 96, 68, 94, 101, 77, 88, 223,
            128, 163, 194, 138, 164, 122, 109, 117, 91, 72, 121, 134, 155, 127, 125, 98, 128,
        ],
        0.75,
        121,
    );
    let mut test = OpTester::with_opset("QLinearConv", 10);
    test.add_attribute_int("group", 3);
    test.add_attribute_ints("pads", &[0, 0, 1, 1]);
    test.add_attribute_ints("strides", &[2, 2]);
    test_q_linear_conv_op(
        &mut test,
        &x,
        &[1, 6, 3, 5],
        &w,
        &[6, 2, 2, 2],
        Some(&b),
        &y,
        &[1, 6, 2, 3],
        false,
    );
}

// QLinearConvTest.Conv1D_U8S8
#[test]
fn conv1_d_u8_s8() {
    let mut test = QLinearConvOpTester::<u8, i8>::new();
    test.generate_random_input(&[3, 24, 15], 0.05, 4);
    test.generate_random_weights(&[32, 24, 3], 0.125, 0);
    test.generate_random_bias();
    test.set_pads(&[1, 1]);
    test.set_output_scale_and_zero_point(0.55, 54);
    test.run();
}

// QLinearConvTest.Conv2D_U8S8_Sym_M64_C64
#[test]
fn conv2_d_u8_s8_sym_m64_c64() {
    for (h, w) in spatial_15_11() {
        let mut test = QLinearConvOpTester::<u8, i8>::new();
        test.generate_random_input(&[1, 64, h, w], 0.05, 4);
        test.generate_random_weights(&[64, 64, 3, 3], 0.125, 0);
        test.generate_random_bias();
        test.set_pads(&[1, 1, 1, 1]);
        test.set_output_scale_and_zero_point(0.55, 54);
        test.run();
    }
}

// QLinearConvTest.Conv2D_U8S8_Sym_M16_C4_Bias
#[test]
fn conv2_d_u8_s8_sym_m16_c4_bias() {
    let mut test = QLinearConvOpTester::<u8, i8>::new();
    test.generate_random_input(&[1, 4, 3, 3], 0.05, 4);
    test.generate_random_weights(&[16, 4, 3, 3], 0.125, 0);
    test.generate_random_bias();
    test.set_pads(&[0, 0, 0, 0]);
    test.set_output_scale_and_zero_point(0.55, 54);
    test.run();
}

// QLinearConvTest.Conv2D_U8S8_Sym_M16_C4_Bias_Pads
#[test]
fn conv2_d_u8_s8_sym_m16_c4_bias_pads() {
    let mut test = QLinearConvOpTester::<u8, i8>::new();
    test.generate_random_input(&[1, 4, 3, 3], 0.05, 4);
    test.generate_random_weights(&[16, 4, 3, 3], 0.125, 0);
    test.generate_random_bias();
    test.set_pads(&[1, 1, 1, 1]);
    test.set_output_scale_and_zero_point(0.55, 54);
    test.run();
}

// QLinearConvTest.Conv2D_U8S8_Sym_M48_C48_Bias_Pads
#[test]
fn conv2_d_u8_s8_sym_m48_c48_bias_pads() {
    for (h, w) in spatial_15_11() {
        let mut test = QLinearConvOpTester::<u8, i8>::new();
        test.generate_random_input(&[1, 48, h, w], 0.05, 4);
        test.generate_random_weights(&[48, 48, 3, 3], 0.125, 0);
        test.generate_random_bias();
        test.set_pads(&[1, 1, 1, 1]);
        test.set_output_scale_and_zero_point(0.55, 54);
        test.run();
    }
}

// QLinearConvTest.Conv2D_U8S8_Sym_M32_C32_Bias_Pads
#[test]
fn conv2_d_u8_s8_sym_m32_c32_bias_pads() {
    for (h, w) in spatial_15_11() {
        let mut test = QLinearConvOpTester::<u8, i8>::new();
        test.generate_random_input(&[1, 32, h, w], 0.05, 4);
        test.generate_random_weights(&[32, 32, 3, 3], 0.125, 0);
        test.generate_random_bias();
        test.set_pads(&[1, 1, 1, 1]);
        test.set_output_scale_and_zero_point(0.55, 54);
        test.run();
    }
}

// QLinearConvTest.Conv2D_U8S8_Sym_M8_C8
#[test]
fn conv2_d_u8_s8_sym_m8_c8() {
    let mut test = QLinearConvOpTester::<u8, i8>::new();
    test.generate_random_input(&[1, 8, 3, 5], 0.85, 4);
    test.generate_random_weights(&[8, 8, 3, 3], 0.125, 0);
    test.generate_random_bias();
    test.set_pads(&[0, 0, 0, 0]);
    test.set_output_scale_and_zero_point(0.55, 54);
    test.run();
}

// QLinearConvTest.Conv2D_U8S8
#[test]
fn conv2_d_u8_s8() {
    for (h, w) in spatial_15_11() {
        let mut test = QLinearConvOpTester::<u8, i8>::new();
        test.generate_random_input(&[3, 24, h, w], 0.05, 4);
        test.generate_random_weights(&[32, 24, 3, 3], 0.125, 0);
        test.generate_random_bias();
        test.set_pads(&[1, 1, 1, 1]);
        test.set_output_scale_and_zero_point(0.55, 54);
        test.run();
    }
}

// QLinearConvTest.Conv3D_U8S8
#[test]
fn conv3_d_u8_s8() {
    let mut test = QLinearConvOpTester::<u8, i8>::new();
    test.generate_random_input(&[2, 2, 15, 11, 6], 0.05, 4);
    test.generate_random_weights(&[5, 2, 3, 3, 3], 0.125, 0);
    test.generate_random_bias();
    test.set_pads(&[1, 1, 1, 1, 1, 1]);
    test.set_output_scale_and_zero_point(0.55, 54);
    test.run();
}

// QLinearConvTest.Conv1D_U8S8_Pointwise
#[test]
fn conv1_d_u8_s8_pointwise() {
    let mut test = QLinearConvOpTester::<u8, i8>::new();
    test.generate_random_input(&[3, 24, 15], 0.05, 4);
    test.generate_random_weights(&[32, 24, 1], 0.125, 0);
    test.generate_random_bias();
    test.set_output_scale_and_zero_point(0.55, 54);
    test.run();
}

// QLinearConvTest.Conv2D_U8S8_Pointwise
#[test]
fn conv2_d_u8_s8_pointwise() {
    for (h, w) in spatial_15_11() {
        let mut test = QLinearConvOpTester::<u8, i8>::new();
        test.generate_random_input(&[3, 24, h, w], 0.05, 4);
        test.generate_random_weights(&[32, 24, 1, 1], 0.125, 0);
        test.generate_random_bias();
        test.set_output_scale_and_zero_point(0.55, 54);
        test.run();
    }
}

// QLinearConvTest.Conv2D_U8U8_Pointwise
#[test]
fn conv2_d_u8_u8_pointwise() {
    let mut test = QLinearConvOpTester::<u8, u8>::new();
    test.generate_random_input(&[3, 24, 19, 19], 0.05, 4);
    test.generate_random_weights(&[32, 24, 1, 1], 0.105, 126);
    test.generate_random_bias();
    test.set_output_scale_and_zero_point(0.75, 114);
    test.run();
}

// QLinearConvTest.Conv3D_U8S8_Pointwise
#[test]
fn conv3_d_u8_s8_pointwise() {
    let mut test = QLinearConvOpTester::<u8, i8>::new();
    test.generate_random_input(&[2, 2, 15, 11, 6], 0.05, 4);
    test.generate_random_weights(&[5, 2, 1, 1, 1], 0.125, 0);
    test.generate_random_bias();
    test.set_output_scale_and_zero_point(0.55, 54);
    test.run();
}

// QLinearConvTest.Conv1D_U8S8_Dilations
#[test]
fn conv1_d_u8_s8_dilations() {
    let mut test = QLinearConvOpTester::<u8, i8>::new();
    test.generate_random_input(&[1, 4, 19], 0.02, 20);
    test.generate_random_weights(&[6, 4, 3], 0.11, 0);
    test.set_dilations(&[2]);
    test.set_output_scale_and_zero_point(0.24, 15);
    test.run();
}

// QLinearConvTest.Conv2D_U8S8_Dilations
#[test]
fn conv2_d_u8_s8_dilations() {
    let mut test = QLinearConvOpTester::<u8, i8>::new();
    test.generate_random_input(&[1, 4, 19, 16], 0.02, 20);
    test.generate_random_weights(&[6, 4, 3, 2], 0.11, 0);
    test.set_dilations(&[2, 2]);
    test.set_output_scale_and_zero_point(0.24, 15);
    test.run();
}

// QLinearConvTest.Conv3D_U8S8_Dilations
#[test]
fn conv3_d_u8_s8_dilations() {
    let mut test = QLinearConvOpTester::<u8, i8>::new();
    test.generate_random_input(&[1, 2, 19, 16, 8], 0.02, 20);
    test.generate_random_weights(&[6, 2, 3, 2, 2], 0.11, 0);
    test.set_dilations(&[2, 2, 2]);
    test.set_output_scale_and_zero_point(0.24, 15);
    test.run();
}

// QLinearConvTest.Conv1D_U8S8_Strides
#[test]
fn conv1_d_u8_s8_strides() {
    let mut test = QLinearConvOpTester::<u8, i8>::new();
    test.generate_random_input(&[1, 7, 18], 0.04, 16);
    test.generate_random_weights(&[5, 7, 2], 0.14, 0);
    test.set_strides(&[2]);
    test.set_output_scale_and_zero_point(0.31, 30);
    test.run();
}

// QLinearConvTest.Conv2D_U8S8_Strides
#[test]
fn conv2_d_u8_s8_strides() {
    let mut test = QLinearConvOpTester::<u8, i8>::new();
    test.generate_random_input(&[1, 7, 18, 24], 0.04, 16);
    test.generate_random_weights(&[5, 7, 2, 3], 0.14, 0);
    test.set_strides(&[2, 2]);
    test.set_output_scale_and_zero_point(0.31, 30);
    test.run();
}

// QLinearConvTest.Conv3D_U8S8_Strides
#[test]
fn conv3_d_u8_s8_strides() {
    let mut test = QLinearConvOpTester::<u8, i8>::new();
    test.generate_random_input(&[1, 3, 18, 24, 18], 0.04, 16);
    test.generate_random_weights(&[2, 3, 2, 3, 2], 0.14, 0);
    test.set_strides(&[2, 2, 2]);
    test.set_output_scale_and_zero_point(0.31, 30);
    test.run();
}

// QLinearConvTest.Conv1D_U8S8_Groups
#[test]
fn conv1_d_u8_s8_groups() {
    let mut test = QLinearConvOpTester::<u8, i8>::new();
    test.generate_random_input(&[1, 8, 13], 0.03, 7);
    test.generate_random_weights(&[12, 4, 3], 0.1, 0);
    test.generate_random_bias();
    test.set_pads(&[1, 1]);
    test.set_groups(2);
    test.set_output_scale_and_zero_point(0.76, 88);
    test.run();
}

// QLinearConvTest.Conv2D_U8S8_Groups
#[test]
fn conv2_d_u8_s8_groups() {
    let mut test = QLinearConvOpTester::<u8, i8>::new();
    test.generate_random_input(&[1, 8, 13, 17], 0.03, 7);
    test.generate_random_weights(&[12, 4, 3, 3], 0.1, 0);
    test.generate_random_bias();
    test.set_pads(&[1, 1, 1, 1]);
    test.set_groups(2);
    test.set_output_scale_and_zero_point(0.76, 88);
    test.run();
}

// QLinearConvTest.Conv3D_U8S8_Groups
#[test]
fn conv3_d_u8_s8_groups() {
    for [d, h, w] in volume_13_17_13() {
        let mut test = QLinearConvOpTester::<u8, i8>::new();
        test.generate_random_input(&[2, 4, d, h, w], 0.03, 7);
        test.generate_random_weights(&[6, 2, 3, 3, 3], 0.1, 0);
        test.generate_random_bias();
        test.set_pads(&[1, 1, 1, 1, 1, 1]);
        test.set_groups(2);
        test.set_output_scale_and_zero_point(0.76, 88);
        test.run();
    }
}

/// The volume of the input of the original's 13 × 17 × 13 grouped tests; under Miri, where those took the longest of
/// the file, 3 × 5 × 4, which still has a padded border and an inside in each dimension. A native run checks both.
fn volume_13_17_13() -> Vec<[i64; 3]> {
    both([13, 17, 13], [3, 5, 4])
}

// QLinearConvTest.Conv2D_U8S8_Groups_PerChannel
#[test]
fn conv2_d_u8_s8_groups_per_channel() {
    let mut test = QLinearConvOpTester::<u8, i8>::new();
    test.generate_random_input(&[1, 8, 13, 17], 0.03, 7);
    test.generate_random_weights(&[10, 4, 3, 3], 0.1, 0);
    test.set_weight_scales(&[0.15, 0.14, 0.11, 0.13, 0.15, 0.09, 0.12, 0.16, 0.17, 0.07]);
    test.generate_random_bias();
    test.set_pads(&[1, 1, 1, 1]);
    test.set_groups(2);
    test.set_output_scale_and_zero_point(0.76, 88);
    test.run();
}

// QLinearConvTest.Conv2D_U8S8_Groups_Pointwise
#[test]
fn conv2_d_u8_s8_groups_pointwise() {
    let mut test = QLinearConvOpTester::<u8, i8>::new();
    test.generate_random_input(&[1, 12, 17, 13], 0.03, 7);
    test.generate_random_weights(&[15, 4, 1, 1], 0.1, 0);
    test.generate_random_bias();
    test.set_groups(3);
    test.set_output_scale_and_zero_point(0.26, 88);
    test.run();
}

// QLinearConvTest.Conv3D_U8S8_Groups_Pointwise
#[test]
fn conv3_d_u8_s8_groups_pointwise() {
    let mut test = QLinearConvOpTester::<u8, i8>::new();
    test.generate_random_input(&[2, 4, 13, 17, 13], 0.03, 7);
    test.generate_random_weights(&[6, 2, 1, 1, 1], 0.1, 0);
    test.generate_random_bias();
    test.set_groups(2);
    test.set_output_scale_and_zero_point(0.26, 88);
    test.run();
}

// QLinearConvTest.Conv1D_U8S8_Depthwise
#[test]
fn conv1_d_u8_s8_depthwise() {
    for weight_zero_point in [0, 2] {
        for channels in miri_sweep(&[7, 8, 9, 16, 25, 40, 64]) {
            let mut test = QLinearConvOpTester::<u8, i8>::new();
            test.generate_random_input(&[1, channels, 25], 0.03, 12);
            test.generate_random_weights(&[channels, 1, 3], 0.1, weight_zero_point);
            test.generate_random_bias();
            test.set_pads(&[1, 1]);
            test.set_groups(channels);
            test.set_output_scale_and_zero_point(0.21, 88);
            test.run();
        }
    }
}

// QLinearConvTest.Conv2D_U8S8_Depthwise
#[test]
fn conv2_d_u8_s8_depthwise() {
    for weight_zero_point in [0, 2] {
        for channels in miri_sweep(&[7, 8, 9, 16, 25, 32, 40, 64]) {
            let mut test = QLinearConvOpTester::<u8, i8>::new();
            test.generate_random_input(&[1, channels, 25, 25], 0.03, 12);
            test.generate_random_weights(&[channels, 1, 5, 5], 0.1, weight_zero_point);
            test.generate_random_bias();
            test.set_pads(&[2, 2, 2, 2]);
            test.set_groups(channels);
            test.set_output_scale_and_zero_point(0.76, 88);
            test.run();
        }
    }
}

// QLinearConvTest.Conv2D_U8S8_Depthwise_PerChannel
#[test]
fn conv2_d_u8_s8_depthwise_per_channel() {
    for weight_zero_point in [0, -2] {
        for channels in miri_sweep(&[
            7,
            8,
            9,
            16,
            40,
            48,
            52,
            64,
            192,
            999,
            1024,
            1024 + 16,
            1024 + 32,
            1024 + 48,
            999,
        ]) {
            let mut test = QLinearConvOpTester::<u8, i8>::new();
            test.generate_random_input(&[1, channels, 17, 17], 0.03, 12);
            test.generate_random_weights(&[channels, 1, 3, 3], 0.1, weight_zero_point);
            let mut weight_scales: Vec<f32> = Vec::new();
            for i in 0..channels {
                weight_scales.push(0.1 + (i as f32) * 0.002);
            }
            test.set_weight_scales(&weight_scales);
            test.generate_random_bias();
            test.set_pads(&[1, 1, 1, 1]);
            test.set_groups(channels);
            test.set_output_scale_and_zero_point(0.76, 88);
            test.run();
        }
    }
}

// QLinearConvTest.Conv2D_U8S8_Depthwise_NoBias
#[test]
fn conv2_d_u8_s8_depthwise_no_bias() {
    for weight_zero_point in [0, 2] {
        let mut test = QLinearConvOpTester::<u8, i8>::new();
        test.generate_random_input(&[1, 88, 19, 19], 0.03, 10);
        test.generate_random_weights(&[88, 1, 3, 3], 0.1, weight_zero_point);
        test.set_pads(&[1, 1, 1, 1]);
        test.set_groups(88);
        test.set_output_scale_and_zero_point(0.76, 88);
        test.run();
    }
}

// QLinearConvTest.Conv2D_U8S8_Depthwise_Kernelsize
#[test]
fn conv2_d_u8_s8_depthwise_kernelsize() {
    test_q_linear_conv2d_depthwise_kernelsize::<u8, i8>();
}

// QLinearConvTest.Conv2D_U8S8_Depthwise_Kernelsize_PerChannel
#[test]
fn conv2_d_u8_s8_depthwise_kernelsize_per_channel() {
    test_q_linear_conv2d_depthwise_kernelsize_per_channel::<u8, i8>();
}

// QLinearConvTest.Conv2D_U8U8_Depthwise
#[test]
fn conv2_d_u8_u8_depthwise() {
    for channels in miri_sweep(&[3, 8, 13, 24, 31, 64]) {
        let mut test = QLinearConvOpTester::<u8, u8>::new();
        test.generate_random_input(&[1, channels, 25, 25], 0.03, 12);
        test.generate_random_weights(&[channels, 1, 3, 3], 0.1, 167);
        test.generate_random_bias();
        test.set_pads(&[2, 0, 2, 0]);
        test.set_groups(channels);
        test.set_output_scale_and_zero_point(0.76, 88);
        test.run();
    }
}

// QLinearConvTest.Conv2D_U8S8_DepthwisePointwise
#[test]
fn conv2_d_u8_s8_depthwise_pointwise() {
    for channels in miri_sweep(&[8, 16, 27]) {
        let mut test = QLinearConvOpTester::<u8, i8>::new();
        test.generate_random_input(&[1, channels, 18, 18], 0.03, 12);
        test.generate_random_weights(&[channels, 1, 1, 1], 0.05, 0);
        test.generate_random_bias();
        test.set_groups(channels);
        test.set_output_scale_and_zero_point(0.24, 88);
        test.run();
    }
}

// QLinearConvTest.Conv3D_U8S8_Depthwise
#[test]
fn conv3_d_u8_s8_depthwise() {
    for channels in miri_sweep(&[6, 8, 31, 64]) {
        let mut test = QLinearConvOpTester::<u8, i8>::new();
        test.generate_random_input(&[1, channels, 15, 11, 13], 0.02, 135);
        test.generate_random_weights(&[channels, 1, 3, 3, 3], 0.09, 0);
        test.generate_random_bias();
        test.set_groups(channels);
        test.set_output_scale_and_zero_point(0.85, 112);
        test.run();
    }
}

// QLinearConvTest.Conv2D_U8S8_Requantize_NoBias
#[test]
fn conv2_d_u8_s8_requantize_no_bias() {
    for channels in miri_sweep(&(1..=32).collect::<Vec<i64>>()) {
        let mut test = QLinearConvOpTester::<u8, i8>::new();
        test.generate_random_input(&[1, 8, 5, 5], 0.05, 4);
        test.generate_random_weights(&[channels, 8, 3, 3], 0.125, 0);
        test.set_pads(&[1, 1, 1, 1]);
        test.set_output_scale_and_zero_point(0.55, 56);
        test.run();
    }
}

// QLinearConvTest.Conv2D_U8S8_Requantize_Bias
#[test]
fn conv2_d_u8_s8_requantize_bias() {
    for channels in miri_sweep(&(1..=32).collect::<Vec<i64>>()) {
        let mut test = QLinearConvOpTester::<u8, i8>::new();
        test.generate_random_input(&[1, 8, 5, 5], 0.05, 4);
        test.generate_random_weights(&[channels, 8, 3, 3], 0.125, 0);
        test.generate_random_bias();
        test.set_pads(&[1, 1, 1, 1]);
        test.set_output_scale_and_zero_point(0.55, 56);
        test.run();
    }
}

// QLinearConvTest.Conv2D_U8S8_Requantize_Bias_PerChannel
#[test]
fn conv2_d_u8_s8_requantize_bias_per_channel() {
    for channels in miri_sweep(&[1, 6, 8, 15, 16, 17, 31, 32, 48, 64, 200]) {
        let mut test = QLinearConvOpTester::<u8, i8>::new();
        test.generate_random_input(&[1, 8, 5, 5], 0.05, 4);
        test.generate_random_weights(&[channels, 8, 3, 3], 0.125, 0);
        let mut weight_scales: Vec<f32> = Vec::new();
        for i in 0..channels {
            weight_scales.push(0.12 + 0.002 * (i as f32));
        }
        test.set_weight_scales(&weight_scales);
        test.generate_random_bias();
        test.set_pads(&[1, 1, 1, 1]);
        test.set_output_scale_and_zero_point(0.55, 56);
        test.run();
    }
}

// QLinearConvTest.Conv1D_S8S8
#[test]
fn conv1_d_s8_s8() {
    let mut test = QLinearConvOpTester::<i8, i8>::new();
    test.generate_random_input(&[3, 24, 15], 0.05, 4);
    test.generate_random_weights(&[32, 24, 3], 0.125, 0);
    test.generate_random_bias();
    test.set_pads(&[1, 1]);
    test.set_output_scale_and_zero_point(0.55, 54);
    test.run();
}

// QLinearConvTest.Conv2D_S8S8_Sym_M64_C64
#[test]
fn conv2_d_s8_s8_sym_m64_c64() {
    for (h, w) in spatial_15_11() {
        let mut test = QLinearConvOpTester::<i8, i8>::new();
        test.generate_random_input(&[1, 64, h, w], 0.05, 4);
        test.generate_random_weights(&[64, 64, 3, 3], 0.125, 0);
        test.generate_random_bias();
        test.set_pads(&[1, 1, 1, 1]);
        test.set_output_scale_and_zero_point(0.55, 54);
        test.run();
    }
}

// QLinearConvTest.Conv2D_S8S8_Sym_M16_C4_Bias
#[test]
fn conv2_d_s8_s8_sym_m16_c4_bias() {
    let mut test = QLinearConvOpTester::<i8, i8>::new();
    test.generate_random_input(&[1, 4, 3, 3], 0.05, 4);
    test.generate_random_weights(&[16, 4, 3, 3], 0.125, 0);
    test.generate_random_bias();
    test.set_pads(&[0, 0, 0, 0]);
    test.set_output_scale_and_zero_point(0.55, 54);
    test.run();
}

// QLinearConvTest.Conv2D_S8S8_Sym_M16_C4_Bias_Pads
#[test]
fn conv2_d_s8_s8_sym_m16_c4_bias_pads() {
    let mut test = QLinearConvOpTester::<i8, i8>::new();
    test.generate_random_input(&[1, 4, 3, 3], 0.05, -4);
    test.generate_random_weights(&[16, 4, 3, 3], 0.125, 0);
    test.generate_random_bias();
    test.set_pads(&[1, 1, 1, 1]);
    test.set_output_scale_and_zero_point(0.55, 54);
    test.run();
}

// QLinearConvTest.Conv2D_S8S8_Sym_M48_C48_Bias_Pads
#[test]
fn conv2_d_s8_s8_sym_m48_c48_bias_pads() {
    for (h, w) in spatial_15_11() {
        let mut test = QLinearConvOpTester::<i8, i8>::new();
        test.generate_random_input(&[1, 48, h, w], 0.05, -4);
        test.generate_random_weights(&[48, 48, 3, 3], 0.125, 0);
        test.generate_random_bias();
        test.set_pads(&[1, 1, 1, 1]);
        test.set_output_scale_and_zero_point(0.55, 54);
        test.run();
    }
}

// QLinearConvTest.Conv2D_S8S8_Sym_M32_C32_Bias_Pads
#[test]
fn conv2_d_s8_s8_sym_m32_c32_bias_pads() {
    for (h, w) in spatial_15_11() {
        let mut test = QLinearConvOpTester::<i8, i8>::new();
        test.generate_random_input(&[1, 32, h, w], 0.05, -4);
        test.generate_random_weights(&[32, 32, 3, 3], 0.125, 0);
        test.generate_random_bias();
        test.set_pads(&[1, 1, 1, 1]);
        test.set_output_scale_and_zero_point(0.55, 54);
        test.run();
    }
}

// QLinearConvTest.Conv2D_S8S8
#[test]
fn conv2_d_s8_s8() {
    for (h, w) in spatial_15_11() {
        let mut test = QLinearConvOpTester::<i8, i8>::new();
        test.generate_random_input(&[3, 24, h, w], 0.05, 4);
        test.generate_random_weights(&[32, 24, 3, 3], 0.125, 0);
        test.generate_random_bias();
        test.set_pads(&[1, 1, 1, 1]);
        test.set_output_scale_and_zero_point(0.55, 54);
        test.run();
    }
}

// QLinearConvTest.Conv3D_S8S8
#[test]
fn conv3_d_s8_s8() {
    let mut test = QLinearConvOpTester::<i8, i8>::new();
    test.generate_random_input(&[2, 2, 15, 11, 6], 0.05, -4);
    test.generate_random_weights(&[5, 2, 3, 3, 3], 0.125, 0);
    test.generate_random_bias();
    test.set_pads(&[1, 1, 1, 1, 1, 1]);
    test.set_output_scale_and_zero_point(0.55, 54);
    test.run();
}

// QLinearConvTest.Conv1D_S8S8_Pointwise
#[test]
fn conv1_d_s8_s8_pointwise() {
    let mut test = QLinearConvOpTester::<i8, i8>::new();
    test.generate_random_input(&[3, 24, 15], 0.05, 4);
    test.generate_random_weights(&[32, 24, 1], 0.125, 0);
    test.generate_random_bias();
    test.set_output_scale_and_zero_point(0.55, 54);
    test.run();
}

// QLinearConvTest.Conv2D_S8S8_Pointwise
#[test]
fn conv2_d_s8_s8_pointwise() {
    for (h, w) in spatial_15_11() {
        let mut test = QLinearConvOpTester::<i8, i8>::new();
        test.generate_random_input(&[3, 24, h, w], 0.05, -4);
        test.generate_random_weights(&[32, 24, 1, 1], 0.125, 0);
        test.generate_random_bias();
        test.set_output_scale_and_zero_point(0.55, -54);
        test.run();
    }
}

// QLinearConvTest.Conv2D_S8U8_Pointwise
#[test]
fn conv2_d_s8_u8_pointwise() {
    let mut test = QLinearConvOpTester::<i8, i8>::new();
    test.generate_random_input(&[3, 24, 19, 19], 0.05, 4);
    test.generate_random_weights(&[32, 24, 1, 1], 0.105, 126);
    test.generate_random_bias();
    test.set_output_scale_and_zero_point(0.75, -14);
    test.run();
}

// QLinearConvTest.Conv3D_S8S8_Pointwise
#[test]
fn conv3_d_s8_s8_pointwise() {
    let mut test = QLinearConvOpTester::<i8, i8>::new();
    test.generate_random_input(&[2, 2, 15, 11, 6], 0.05, 4);
    test.generate_random_weights(&[5, 2, 1, 1, 1], 0.125, 0);
    test.generate_random_bias();
    test.set_output_scale_and_zero_point(0.55, 54);
    test.run();
}

// QLinearConvTest.Conv1D_S8S8_Dilations
#[test]
fn conv1_d_s8_s8_dilations() {
    let mut test = QLinearConvOpTester::<i8, i8>::new();
    test.generate_random_input(&[1, 4, 19], 0.02, 20);
    test.generate_random_weights(&[6, 4, 3], 0.11, 0);
    test.set_dilations(&[2]);
    test.set_output_scale_and_zero_point(0.24, -15);
    test.run();
}

// QLinearConvTest.Conv2D_S8S8_Dilations
#[test]
fn conv2_d_s8_s8_dilations() {
    let mut test = QLinearConvOpTester::<i8, i8>::new();
    test.generate_random_input(&[1, 4, 19, 16], 0.02, -20);
    test.generate_random_weights(&[6, 4, 3, 2], 0.11, 0);
    test.set_dilations(&[2, 2]);
    test.set_output_scale_and_zero_point(0.24, 15);
    test.run();
}

// QLinearConvTest.Conv3D_S8S8_Dilations
#[test]
fn conv3_d_s8_s8_dilations() {
    let mut test = QLinearConvOpTester::<i8, i8>::new();
    test.generate_random_input(&[1, 2, 19, 16, 8], 0.02, 20);
    test.generate_random_weights(&[6, 2, 3, 2, 2], 0.11, 0);
    test.set_dilations(&[2, 2, 2]);
    test.set_output_scale_and_zero_point(0.24, -15);
    test.run();
}

// QLinearConvTest.Conv1D_S8S8_Strides
#[test]
fn conv1_d_s8_s8_strides() {
    let mut test = QLinearConvOpTester::<i8, i8>::new();
    test.generate_random_input(&[1, 7, 18], 0.04, 16);
    test.generate_random_weights(&[5, 7, 2], 0.14, 0);
    test.set_strides(&[2]);
    test.set_output_scale_and_zero_point(0.31, 30);
    test.run();
}

// QLinearConvTest.Conv2D_S8S8_Strides
#[test]
fn conv2_d_s8_s8_strides() {
    let mut test = QLinearConvOpTester::<i8, i8>::new();
    test.generate_random_input(&[1, 7, 18, 24], 0.04, 16);
    test.generate_random_weights(&[5, 7, 2, 3], 0.14, 0);
    test.set_strides(&[2, 2]);
    test.set_output_scale_and_zero_point(0.31, -30);
    test.run();
}

// QLinearConvTest.Conv3D_S8S8_Strides
#[test]
fn conv3_d_s8_s8_strides() {
    let mut test = QLinearConvOpTester::<i8, i8>::new();
    test.generate_random_input(&[1, 3, 18, 24, 18], 0.04, -16);
    test.generate_random_weights(&[2, 3, 2, 3, 2], 0.14, 0);
    test.set_strides(&[2, 2, 2]);
    test.set_output_scale_and_zero_point(0.31, 30);
    test.run();
}

// QLinearConvTest.Conv1D_S8S8_Groups
#[test]
fn conv1_d_s8_s8_groups() {
    let mut test = QLinearConvOpTester::<i8, i8>::new();
    test.generate_random_input(&[1, 8, 13], 0.03, -7);
    test.generate_random_weights(&[12, 4, 3], 0.1, 0);
    test.generate_random_bias();
    test.set_pads(&[1, 1]);
    test.set_groups(2);
    test.set_output_scale_and_zero_point(0.76, -88);
    test.run();
}

// QLinearConvTest.Conv2D_S8S8_Groups
#[test]
fn conv2_d_s8_s8_groups() {
    let mut test = QLinearConvOpTester::<i8, i8>::new();
    test.generate_random_input(&[1, 8, 13, 17], 0.03, 7);
    test.generate_random_weights(&[12, 4, 3, 3], 0.1, 0);
    test.generate_random_bias();
    test.set_pads(&[1, 1, 1, 1]);
    test.set_groups(2);
    test.set_output_scale_and_zero_point(0.76, -88);
    test.run();
}

// QLinearConvTest.Conv3D_S8S8_Groups
#[test]
fn conv3_d_s8_s8_groups() {
    for [d, h, w] in volume_13_17_13() {
        let mut test = QLinearConvOpTester::<i8, i8>::new();
        test.generate_random_input(&[2, 4, d, h, w], 0.03, 7);
        test.generate_random_weights(&[6, 2, 3, 3, 3], 0.1, 0);
        test.generate_random_bias();
        test.set_pads(&[1, 1, 1, 1, 1, 1]);
        test.set_groups(2);
        test.set_output_scale_and_zero_point(0.76, -88);
        test.run();
    }
}

// QLinearConvTest.Conv2D_S8S8_Groups_PerChannel
#[test]
fn conv2_d_s8_s8_groups_per_channel() {
    let mut test = QLinearConvOpTester::<i8, i8>::new();
    test.generate_random_input(&[1, 8, 13, 17], 0.03, -7);
    test.generate_random_weights(&[10, 4, 3, 3], 0.1, 0);
    test.set_weight_scales(&[0.15, 0.14, 0.11, 0.13, 0.15, 0.09, 0.12, 0.16, 0.17, 0.07]);
    test.generate_random_bias();
    test.set_pads(&[1, 1, 1, 1]);
    test.set_groups(2);
    test.set_output_scale_and_zero_point(0.76, 88);
    test.run();
}

// QLinearConvTest.Conv2D_S8S8_Groups_Pointwise
#[test]
fn conv2_d_s8_s8_groups_pointwise() {
    let mut test = QLinearConvOpTester::<i8, i8>::new();
    test.generate_random_input(&[1, 12, 17, 13], 0.03, 7);
    test.generate_random_weights(&[15, 4, 1, 1], 0.1, 0);
    test.generate_random_bias();
    test.set_groups(3);
    test.set_output_scale_and_zero_point(0.26, -8);
    test.run();
}

// QLinearConvTest.Conv3D_S8S8_Groups_Pointwise
#[test]
fn conv3_d_s8_s8_groups_pointwise() {
    let mut test = QLinearConvOpTester::<i8, i8>::new();
    test.generate_random_input(&[2, 4, 13, 17, 13], 0.03, 7);
    test.generate_random_weights(&[6, 2, 1, 1, 1], 0.1, 0);
    test.generate_random_bias();
    test.set_groups(2);
    test.set_output_scale_and_zero_point(0.26, 8);
    test.run();
}

// QLinearConvTest.Conv1D_S8S8_Depthwise
#[test]
fn conv1_d_s8_s8_depthwise() {
    for weight_zero_point in [-2, 0, 2] {
        for channels in miri_sweep(&[7, 8, 9, 16, 25, 64]) {
            let mut test = QLinearConvOpTester::<i8, i8>::new();
            test.generate_random_input(&[1, channels, 25], 0.03, 12);
            test.generate_random_weights(&[channels, 1, 3], 0.1, weight_zero_point);
            test.generate_random_bias();
            test.set_pads(&[1, 1]);
            test.set_groups(channels);
            test.set_output_scale_and_zero_point(0.21, -8);
            test.run();
        }
    }
}

// QLinearConvTest.Conv2D_S8S8_Depthwise
#[test]
fn conv2_d_s8_s8_depthwise() {
    for weight_zero_point in [-2, 0, 2] {
        for channels in miri_sweep(&[7, 8, 9, 16, 25, 32, 64]) {
            let mut test = QLinearConvOpTester::<i8, i8>::new();
            test.generate_random_input(&[1, channels, 25, 25], 0.03, 12);
            test.generate_random_weights(&[channels, 1, 5, 5], 0.1, weight_zero_point);
            test.generate_random_bias();
            test.set_pads(&[2, 2, 2, 2]);
            test.set_groups(channels);
            test.set_output_scale_and_zero_point(0.76, 8);
            test.run();
        }
    }
}

// QLinearConvTest.Conv2D_S8S8_Depthwise_PerChannel
#[test]
fn conv2_d_s8_s8_depthwise_per_channel() {
    for weight_zero_point in [0, -2] {
        for channels in miri_sweep(&[
            7,
            8,
            9,
            16,
            40,
            48,
            52,
            64,
            192,
            999,
            1024,
            1024 + 16,
            1024 + 32,
            1024 + 48,
            999,
        ]) {
            let mut test = QLinearConvOpTester::<i8, i8>::new();
            test.generate_random_input(&[1, channels, 17, 17], 0.03, 12);
            test.generate_random_weights(&[channels, 1, 3, 3], 0.1, weight_zero_point);
            let mut weight_scales: Vec<f32> = Vec::new();
            for i in 0..channels {
                weight_scales.push(0.1 + (i as f32) * 0.002);
            }
            test.set_weight_scales(&weight_scales);
            test.generate_random_bias();
            test.set_pads(&[1, 1, 1, 1]);
            test.set_groups(channels);
            test.set_output_scale_and_zero_point(0.76, -8);
            test.run();
        }
    }
}

// QLinearConvTest.Conv2D_S8S8_Depthwise_NoBias
#[test]
fn conv2_d_s8_s8_depthwise_no_bias() {
    for weight_zero_point in [0, 2] {
        let mut test = QLinearConvOpTester::<i8, i8>::new();
        test.generate_random_input(&[1, 80, 19, 19], 0.03, -10);
        test.generate_random_weights(&[80, 1, 3, 3], 0.1, weight_zero_point);
        test.set_pads(&[1, 1, 1, 1]);
        test.set_groups(80);
        test.set_output_scale_and_zero_point(0.76, 8);
        test.run();
    }
}

// QLinearConvTest.Conv2D_S8U8_Depthwise
#[test]
fn conv2_d_s8_u8_depthwise() {
    for channels in miri_sweep(&[3, 8, 13, 24, 31, 64]) {
        let mut test = QLinearConvOpTester::<i8, i8>::new();
        test.generate_random_input(&[1, channels, 25, 25], 0.03, 12);
        test.generate_random_weights(&[channels, 1, 3, 3], 0.1, -15);
        test.generate_random_bias();
        test.set_pads(&[2, 0, 2, 0]);
        test.set_groups(channels);
        test.set_output_scale_and_zero_point(0.76, 8);
        test.run();
    }
}

// QLinearConvTest.Conv2D_S8S8_DepthwisePointwise
#[test]
fn conv2_d_s8_s8_depthwise_pointwise() {
    let mut test = QLinearConvOpTester::<i8, i8>::new();
    test.generate_random_input(&[1, 27, 18, 18], 0.03, 12);
    test.generate_random_weights(&[27, 1, 1, 1], 0.05, 0);
    test.generate_random_bias();
    test.set_groups(27);
    test.set_output_scale_and_zero_point(0.24, -8);
    test.run();
}

// QLinearConvTest.Conv3D_S8S8_Depthwise
#[test]
fn conv3_d_s8_s8_depthwise() {
    for channels in miri_sweep(&[6, 8, 31, 64]) {
        let mut test = QLinearConvOpTester::<i8, i8>::new();
        test.generate_random_input(&[1, channels, 15, 11, 13], 0.02, 7);
        test.generate_random_weights(&[channels, 1, 3, 3, 3], 0.09, 0);
        test.generate_random_bias();
        test.set_groups(channels);
        test.set_output_scale_and_zero_point(0.85, -16);
        test.run();
    }
}

// QLinearConvTest.Conv2D_S8S8_Requantize_NoBias
#[test]
fn conv2_d_s8_s8_requantize_no_bias() {
    for channels in miri_sweep(&(1..=32).collect::<Vec<i64>>()) {
        let mut test = QLinearConvOpTester::<i8, i8>::new();
        test.generate_random_input(&[1, 8, 5, 5], 0.05, -40);
        test.generate_random_weights(&[channels, 8, 3, 3], 0.125, 0);
        test.set_pads(&[1, 1, 1, 1]);
        test.set_output_scale_and_zero_point(0.55, -18);
        test.run();
    }
}

// QLinearConvTest.Conv2D_S8S8_Requantize_Bias
#[test]
fn conv2_d_s8_s8_requantize_bias() {
    for channels in miri_sweep(&(1..=32).collect::<Vec<i64>>()) {
        let mut test = QLinearConvOpTester::<i8, i8>::new();
        test.generate_random_input(&[1, 8, 5, 5], 0.05, -60);
        test.generate_random_weights(&[channels, 8, 3, 3], 0.125, 0);
        test.generate_random_bias();
        test.set_pads(&[1, 1, 1, 1]);
        test.set_output_scale_and_zero_point(0.55, -56);
        test.run();
    }
}

// QLinearConvTest.Conv2D_S8S8_Requantize_Bias_PerChannel
#[test]
fn conv2_d_s8_s8_requantize_bias_per_channel() {
    for channels in miri_sweep(&[1, 6, 8, 15, 16, 17, 31, 32, 48, 64, 200]) {
        let mut test = QLinearConvOpTester::<i8, i8>::new();
        test.generate_random_input(&[1, 8, 5, 5], 0.05, 4);
        test.generate_random_weights(&[channels, 8, 3, 3], 0.125, 0);
        let mut weight_scales: Vec<f32> = Vec::new();
        for i in 0..channels {
            weight_scales.push(0.12 + 0.002 * (i as f32));
        }
        test.set_weight_scales(&weight_scales);
        test.generate_random_bias();
        test.set_pads(&[1, 1, 1, 1]);
        test.set_output_scale_and_zero_point(0.55, -64);
        test.run();
    }
}

// QLinearConvTest.Conv2D_U8U8_PerChannelZeroPoints
#[test]
fn conv2_d_u8_u8_per_channel_zero_points() {
    for channels in miri_sweep(&[2, 4, 8, 16, 32]) {
        let mut test = QLinearConvOpTester::<u8, u8>::new();
        test.generate_random_input(&[1, 3, 9, 9], 0.05, 128);
        test.generate_random_weights(&[channels, 3, 3, 3], 0.1, 128);
        let mut weight_scales: Vec<f32> = Vec::new();
        let mut weight_zero_points: Vec<u8> = Vec::new();
        for i in 0..channels {
            weight_scales.push(0.1 + (i as f32) * 0.002);
            weight_zero_points.push((100 + i * 5) as u8);
        }
        test.set_weight_scales(&weight_scales);
        test.set_weight_zero_points(&weight_zero_points);
        test.generate_random_bias();
        test.set_pads(&[1, 1, 1, 1]);
        test.set_output_scale_and_zero_point(0.55, 128);
        test.run();
    }
}

// QLinearConvTest.Conv2D_U8S8_PerChannelZeroPoints
#[test]
fn conv2_d_u8_s8_per_channel_zero_points() {
    for channels in miri_sweep(&[2, 4, 8, 16, 32]) {
        let mut test = QLinearConvOpTester::<u8, i8>::new();
        test.generate_random_input(&[1, 3, 9, 9], 0.05, 128);
        test.generate_random_weights(&[channels, 3, 3, 3], 0.1, 0);
        let mut weight_scales: Vec<f32> = Vec::new();
        let mut weight_zero_points: Vec<i8> = Vec::new();
        for i in 0..channels {
            weight_scales.push(0.1 + (i as f32) * 0.002);
            weight_zero_points.push((-8 + i * 3) as i8);
        }
        test.set_weight_scales(&weight_scales);
        test.set_weight_zero_points(&weight_zero_points);
        test.generate_random_bias();
        test.set_pads(&[1, 1, 1, 1]);
        test.set_output_scale_and_zero_point(0.55, 128);
        test.run();
    }
}

// QLinearConvTest.Conv2D_S8S8_PerChannelZeroPoints
#[test]
fn conv2_d_s8_s8_per_channel_zero_points() {
    for channels in miri_sweep(&[2, 4, 8, 16, 32]) {
        let mut test = QLinearConvOpTester::<i8, i8>::new();
        test.generate_random_input(&[1, 4, 7, 7], 0.05, 4);
        test.generate_random_weights(&[channels, 4, 3, 3], 0.1, 0);
        let mut weight_scales: Vec<f32> = Vec::new();
        let mut weight_zero_points: Vec<i8> = Vec::new();
        for i in 0..channels {
            weight_scales.push(0.1 + (i as f32) * 0.003);
            weight_zero_points.push((-10 + i * 3) as i8);
        }
        test.set_weight_scales(&weight_scales);
        test.set_weight_zero_points(&weight_zero_points);
        test.generate_random_bias();
        test.set_pads(&[1, 1, 1, 1]);
        test.set_output_scale_and_zero_point(0.55, -8);
        test.run();
    }
}

// QLinearConvTest.Conv2D_U8U8_Groups_PerChannelZeroPoints
#[test]
fn conv2_d_u8_u8_groups_per_channel_zero_points() {
    for channels in miri_sweep(&[4, 8, 16]) {
        let mut test = QLinearConvOpTester::<u8, u8>::new();
        test.generate_random_input(&[1, 8, 9, 9], 0.05, 128);
        test.generate_random_weights(&[channels, 4, 3, 3], 0.1, 128);
        let mut weight_scales: Vec<f32> = Vec::new();
        let mut weight_zero_points: Vec<u8> = Vec::new();
        for i in 0..channels {
            weight_scales.push(0.1 + (i as f32) * 0.002);
            weight_zero_points.push((80 + i * 7) as u8);
        }
        test.set_weight_scales(&weight_scales);
        test.set_weight_zero_points(&weight_zero_points);
        test.generate_random_bias();
        test.set_pads(&[1, 1, 1, 1]);
        test.set_groups(2);
        test.set_output_scale_and_zero_point(0.55, 128);
        test.run();
    }
}

// QLinearConvTest.Conv2D_S8S8_DepthwiseFallback_PerChannelZeroPoints
#[test]
fn conv2_d_s8_s8_depthwise_fallback_per_channel_zero_points() {
    let channels: i64 = 8;
    let mut test = QLinearConvOpTester::<i8, i8>::new();
    test.generate_random_input(&[1, channels, 9, 9], 0.05, 4);
    test.generate_random_weights(&[channels, 1, 3, 3], 0.1, 0);
    let mut weight_scales: Vec<f32> = Vec::new();
    let mut weight_zero_points: Vec<i8> = Vec::new();
    for i in 0..channels {
        weight_scales.push(0.1 + (i as f32) * 0.003);
        weight_zero_points.push((-10 + i * 3) as i8);
    }
    test.set_weight_scales(&weight_scales);
    test.set_weight_zero_points(&weight_zero_points);
    test.generate_random_bias();
    test.set_pads(&[1, 1, 1, 1]);
    test.set_groups(channels);
    test.set_output_scale_and_zero_point(0.55, -8);
    test.run();
}

// QLinearConvTest.Conv2D_S8S8_Depthwise_PerChannelUniformZeroPoints
#[test]
fn conv2_d_s8_s8_depthwise_per_channel_uniform_zero_points() {
    let channels: i64 = 8;
    let mut test = QLinearConvOpTester::<i8, i8>::new();
    test.generate_random_input(&[1, channels, 9, 9], 0.05, 4);
    test.generate_random_weights(&[channels, 1, 3, 3], 0.1, 0);
    let mut weight_scales: Vec<f32> = Vec::new();
    let mut weight_zero_points: Vec<i8> = Vec::new();
    for i in 0..channels {
        weight_scales.push(0.1 + (i as f32) * 0.003);
        weight_zero_points.push(-7_i8);
    }
    test.set_weight_scales(&weight_scales);
    test.set_weight_zero_points(&weight_zero_points);
    test.generate_random_bias();
    test.set_pads(&[1, 1, 1, 1]);
    test.set_groups(channels);
    test.set_output_scale_and_zero_point(0.55, -8);
    test.run();
}

// QLinearConvTest.Conv2D_S8S8_Depthwise_Kernelsize
#[test]
fn conv2_d_s8_s8_depthwise_kernelsize() {
    test_q_linear_conv2d_depthwise_kernelsize::<i8, i8>();
}

// QLinearConvTest.Conv2D_S8S8_Depthwise_Kernelsize_PerChannel
#[test]
fn conv2_d_s8_s8_depthwise_kernelsize_per_channel() {
    test_q_linear_conv2d_depthwise_kernelsize_per_channel::<i8, i8>();
}

// QLinearConvTest.SharedPrepackedWeights
#[test]
fn shared_prepacked_weights() {
    let x = QuantizedTensor::from_floats(&[
        0.45246148,
        0.15498269,
        0.11199361,
        -0.39421093,
        0.2626859,
        0.13414544,
        -0.27184486,
        -0.43028733,
        -0.26825494,
        0.3893144,
        -0.13631997,
        -0.009590477,
        -0.48771554,
        -0.25256503,
        -0.28128976,
        0.40432018,
        0.07795024,
        0.32698178,
        0.13114393,
        -0.44164258,
        0.124469995,
        0.36739975,
        0.1698916,
        0.20087445,
        0.23339951,
        0.3861373,
        0.111172974,
        0.3877098,
        0.2081275,
        -0.3429794,
        -0.029246658,
        -0.20483524,
        -0.19244328,
        -0.11104947,
        -0.3283049,
        -0.018006772,
        0.36189467,
        -0.40949053,
        -0.18248388,
        -0.33494538,
        -0.3409108,
        0.00649786,
        0.45375645,
        0.08006561,
        -0.1478875,
        0.034442365,
        -0.33322954,
        0.060492396,
        0.42619407,
    ]);
    let w = QuantizedTensor::from_floats(&[-0.44062617]);
    let y = QuantizedTensor::from_floats(&[
        -0.19936638,
        -0.06828943,
        -0.049347315,
        0.17369966,
        -0.11574628,
        -0.059107993,
        0.11978196,
        0.18959586,
        0.118200146,
        -0.17154212,
        0.060066145,
        0.004225815,
        0.21490024,
        0.11128676,
        0.12394363,
        -0.17815405,
        -0.034346916,
        -0.14407673,
        -0.057785448,
        0.19459929,
        -0.054844737,
        -0.16188595,
        -0.07485868,
        -0.08851054,
        -0.102841936,
        -0.1701422,
        -0.048985723,
        -0.17083508,
        -0.091706425,
        0.1511257,
        0.012886843,
        0.09025577,
        0.08479555,
        0.048931304,
        0.14465973,
        0.007934255,
        -0.15946026,
        0.18043225,
        0.08040717,
        0.1475857,
        0.15021423,
        -0.0028631273,
        -0.19993697,
        -0.035279002,
        0.065163106,
        -0.015176208,
        0.14682966,
        -0.026654534,
        -0.18779226,
    ]);
    let mut test = OpTester::with_opset("QLinearConv", 10);
    test.add_input::<u8>(&[1, 1, 7, 7], &x.quantized);
    test.add_input_initializer::<f32>(&[], &[x.scale], true);
    test.add_input_initializer::<u8>(&[], &[x.zero_point], true);
    test.add_input_initializer::<u8>(&[1, 1, 1, 1], &w.quantized, true);
    test.add_input_initializer::<f32>(&[], &[w.scale], true);
    test.add_input_initializer::<u8>(&[], &[w.zero_point], true);
    test.add_input_initializer::<f32>(&[], &[y.scale], true);
    test.add_input_initializer::<u8>(&[], &[y.zero_point], true);
    test.add_output::<u8>(&[1, 1, 7, 7], &y.quantized);
    test.run();
    let session_1 = test.pre_packed_weights();
    if session_1 == 0 {
        return;
    }
    test.run();
    assert_eq!(test.pre_packed_weights() - session_1, session_1);
}
