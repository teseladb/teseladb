// Origin: 02d1d5af0db54e008f34a95404d6e33813786f7fcfc0757fe7d6af3719bb1705
// Origin: f2e4c459bc4c2ddc0379666c1aec7b7791db0d06155df5642635d8aa451b130a
// Origin: b9062147aa97ed7eef40443af91ea3b6dcca70a5697406ec13f1f2d321a61405
// Origin: ba8c286b54155a88140e353aed81bfb077c591a4a37b41a74f0f0ca839d31fed
// Origin: 8e7cfa3487dde882872cd12976383f60ffa1b1cc0fa29702082f1128f83d543e
// Origin: 6efc4c66f53bb5e7985517599ccdc696d7af0d110a3893af52cbe5d8c304e058
// Origin: 347b4124ba752107770033aabc8018fbbef98992ec2e925965c9c8fa5308a5ec
//! The tests of the original for the activation operators (026 T241, FR-117, FR-128), translated from its activation
//! tests on the CPU (`test/providers/cpu/activation`) and those of Clip, Softmax, LogSoftmax, Hardmax and Shrink: the
//! cases of the types of contracts/graph-runtime.md; those of 16-bit floats, of the training gradients and of other
//! providers stay out. Tanh and PRelu have their tests with their kernels (math/unary, math/binary). After them, one
//! test runs every kernel of `import/runtime-ops.tsv` of the family, each version range at its first and last opset
//! and each element type.

use teseladb_infer::tensor::Element;

use crate::tests::support::{LATEST_OPSET, OpTester, activation_inputs_f32, uniform};

/// The original's `TestActivationOp`: `op` at `opset` with `attributes` on each set of `inputs`, against `f` of each
/// element.
fn activation<T: Element>(
    op: &'static str,
    opset: i64,
    inputs: &[Vec<T>],
    f: impl Fn(T) -> T,
    attributes: &[(&str, f32)],
    strings: &[(&str, &str)],
) {
    for input in inputs {
        let mut test = OpTester::with_opset(op, opset);
        for &(name, value) in attributes {
            test.add_attribute_float(name, value);
        }
        for &(name, value) in strings {
            test.add_attribute_string(name, value);
        }
        let output: Vec<T> = input.iter().map(|&x| f(x)).collect();
        test.add_input::<T>(&[input.len()], input);
        test.add_output::<T>(&[output.len()], &output);
        test.run();
    }
}

/// The original's inputs of double: as those of float, without the random batches.
fn inputs_f64() -> Vec<Vec<f64>> {
    vec![vec![
        -1.0,
        0.0,
        1.0,
        100.0,
        -100.0,
        1000.0,
        -1000.0,
        f64::MIN_POSITIVE,
        f64::MIN_POSITIVE / 10.0,
        -f64::MIN_POSITIVE / 10.0,
        f64::MAX,
        -f64::MAX,
        f64::INFINITY,
    ]]
}

/// The original's inputs of `ActivationOpNoInfTest`: no infinity and no value whose exponential overflows.
fn no_inf_inputs_f32() -> Vec<Vec<f32>> {
    let mut sets = vec![vec![
        -1.0,
        0.0,
        1.0,
        f32::MIN_POSITIVE,
        f32::MIN_POSITIVE / 10.0,
        -f32::MIN_POSITIVE / 10.0,
        f32::MAX,
        -f32::MAX,
    ]];
    let sizes: &[usize] = if cfg!(miri) { &[1, 2, 4, 9, 33] } else { &[1, 2, 4, 9, 100_000] };
    for (i, &n) in sizes.iter().enumerate() {
        sets.push(uniform(i as u64 + 11, n, -1.0, 1.0));
    }
    sets
}

const NONE: &[(&str, &str)] = &[];

#[test]
fn sigmoid() {
    let sigmoid_f32 = |x: f32| {
        let y = 1.0 / (1.0 + (-x.abs()).exp());
        if x > 0.0 { y } else { 1.0 - y }
    };
    let sigmoid_f64 = |x: f64| {
        let y = 1.0 / (1.0 + (-x.abs()).exp());
        if x > 0.0 { y } else { 1.0 - y }
    };
    activation::<f32>("Sigmoid", 7, &activation_inputs_f32(), sigmoid_f32, &[], NONE);
    activation::<f64>("Sigmoid", 7, &inputs_f64(), sigmoid_f64, &[], NONE);
}

// The original checks with its own verifier that every output of Sigmoid is in [0, 1].
#[test]
fn sigmoid_outputs_stay_in_0_1() {
    for input in activation_inputs_f32() {
        let mut test = OpTester::with_opset("Sigmoid", 7);
        test.add_input::<f32>(&[input.len()], &input);
        test.add_output::<f32>(&[input.len()], &vec![0.0; input.len()]);
        let got = test.outputs().expect("Sigmoid runs");
        let values = got[0].to_vec::<f32>().expect("floats");
        assert!(values.iter().all(|v| (0.0..=1.0).contains(v)), "{values:?}");
    }
}

#[test]
fn hard_sigmoid() {
    let (alpha, beta) = (0.2f32, 0.5f32);
    activation::<f32>(
        "HardSigmoid",
        7,
        &activation_inputs_f32(),
        |x| (alpha * x + beta).clamp(0.0, 1.0),
        &[("alpha", alpha), ("beta", beta)],
        NONE,
    );
}

#[test]
fn relu() {
    activation::<f32>("Relu", 7, &activation_inputs_f32(), |x| x.max(0.0), &[], NONE);
    activation::<f64>("Relu", 7, &inputs_f64(), |x| x.max(0.0), &[], NONE);
    let int8 = vec![vec![-1i8, -5, 0, 1, 5, 100, -100, i8::MIN, i8::MAX]];
    activation::<i8>("Relu", 14, &int8, |x| x.max(0), &[], NONE);
}

#[test]
fn elu() {
    let alpha = 0.1f32;
    activation::<f32>(
        "Elu",
        7,
        &activation_inputs_f32(),
        |x| if x >= 0.0 { x } else { alpha * (x.exp() - 1.0) },
        &[("alpha", alpha)],
        NONE,
    );
}

#[test]
fn celu() {
    let alpha = -0.5f32;
    activation::<f32>(
        "Celu",
        12,
        &activation_inputs_f32(),
        |x| 0f32.max(x) + 0f32.min(alpha * ((x / alpha).exp() - 1.0)),
        &[("alpha", alpha)],
        NONE,
    );
}

#[test]
fn leaky_relu() {
    let alpha = 0.1f32;
    activation::<f32>(
        "LeakyRelu",
        7,
        &activation_inputs_f32(),
        |x| if x >= 0.0 { x } else { alpha * x },
        &[("alpha", alpha)],
        NONE,
    );
}

#[test]
fn thresholded_relu() {
    let alpha = 0.1f32;
    activation::<f32>(
        "ThresholdedRelu",
        10,
        &activation_inputs_f32(),
        |x| if x >= alpha { x } else { 0.0 },
        &[("alpha", alpha)],
        NONE,
    );
}

#[test]
fn selu() {
    for (alpha, gamma) in [(1.6732f32, 1.0507f32), (1.8, 0.5)] {
        activation::<f32>(
            "Selu",
            7,
            &activation_inputs_f32(),
            |x| if x <= 0.0 { gamma * (alpha * x.exp() - alpha) } else { gamma * x },
            &[("alpha", alpha), ("gamma", gamma)],
            NONE,
        );
    }
}

#[test]
fn selu_gh10726() {
    let (alpha, gamma) = (-2.0f32, -3.0f32);
    activation::<f32>(
        "Selu",
        7,
        &[vec![1.0, -1.0]],
        |x| if x <= 0.0 { gamma * (alpha * x.exp() - alpha) } else { gamma * x },
        &[("alpha", alpha), ("gamma", gamma)],
        NONE,
    );
}

fn softplus(x: f32) -> f32 {
    if x > 0.0 { x + (-x).exp().ln_1p() } else { x.exp().ln_1p() }
}

#[test]
fn softplus_at_7_and_22() {
    activation::<f32>("Softplus", 7, &activation_inputs_f32(), softplus, &[], NONE);
    let input = vec![vec![-1.0, 0.0, 1.0, -5.0, 5.0, -100.0, 100.0]];
    activation::<f32>("Softplus", 22, &input, softplus, &[], NONE);
}

#[test]
fn softsign_at_7_and_22() {
    for opset in [7, 22] {
        activation::<f32>(
            "Softsign",
            opset,
            &no_inf_inputs_f32(),
            |x| x / (1.0 + x.abs()),
            &[],
            NONE,
        );
    }
}

/// The error function in double, by its series near 0 and its continued fraction away from it.
fn erf(x: f64) -> f64 {
    if x.is_nan() {
        return x;
    }
    let a = x.abs();
    // Beyond 6 the complement is below half the double's epsilon: the error function rounds to 1.
    if a >= 6.0 {
        return 1f64.copysign(x);
    }
    if a < 2.5 {
        let (mut term, mut sum, mut n) = (a, a, 0.0);
        while term.abs() > 1e-17 * sum.abs() {
            n += 1.0;
            term *= -a * a / n;
            sum += term / (2.0 * n + 1.0);
        }
        return (2.0 / std::f64::consts::PI.sqrt() * sum).copysign(x);
    }
    let mut fraction = 0.0;
    for k in (1..60).rev() {
        fraction = f64::from(k) / 2.0 / (a + fraction);
    }
    let erfc = (-a * a).exp() / std::f64::consts::PI.sqrt() / (a + fraction);
    (1.0 - erfc).copysign(x)
}

#[test]
fn onnx_gelu() {
    let none = |x: f32| {
        (0.5 * f64::from(x) * (1.0 + erf(f64::from(x) * std::f64::consts::FRAC_1_SQRT_2))) as f32
    };
    activation::<f32>("Gelu", 20, &activation_inputs_f32(), none, &[], &[("approximate", "none")]);
    activation::<f32>("Gelu", 20, &activation_inputs_f32(), none, &[], NONE);
    let tanh = |x: f32| {
        let x = f64::from(x);
        let inner = (2.0 / std::f64::consts::PI).sqrt() * (x + 0.044715 * x * x * x);
        // Beyond 20 the hyperbolic tangent rounds to 1 in double.
        let t = if inner.abs() >= 20.0 { 1f64.copysign(inner) } else { inner.tanh() };
        (0.5 * x * (1.0 + t)) as f32
    };
    activation::<f32>("Gelu", 20, &activation_inputs_f32(), tanh, &[], &[("approximate", "tanh")]);
}

#[test]
fn gelu_refuses_another_approximation() {
    let mut test = OpTester::with_opset("Gelu", 20);
    test.add_attribute_string("approximate", "fast");
    test.add_input::<f32>(&[1], &[1.0]).add_output::<f32>(&[1], &[1.0]);
    test.run_expect_failure("Unsupported approximation_algorithm: fast");
}

// Clip.

const CLIP_X: [f32; 9] = [11.0, 4.4, 432.3, -1.3, 3.5, 64.0, -5.4, 9.3, 82.4];

#[test]
fn clip_6_with_attributes() {
    let mut test = OpTester::with_opset("Clip", 7);
    test.add_attribute_float("min", -10.0).add_attribute_float("max", 10.0);
    test.add_input::<f32>(&[3, 3], &CLIP_X);
    test.add_output::<f32>(&[3, 3], &[10.0, 4.4, 10.0, -1.3, 3.5, 10.0, -5.4, 9.3, 10.0]);
    test.run();
}

#[test]
fn clip_default_keeps_every_value() {
    let mut test = OpTester::with_opset("Clip", 12);
    test.add_input::<f32>(&[3, 3], &CLIP_X).add_output::<f32>(&[3, 3], &CLIP_X);
    test.run();
    let x: [i8; 9] = [11, 4, 127, -1, 3, 64, -5, 9, 82];
    let mut test = OpTester::with_opset("Clip", 12);
    test.add_input::<i8>(&[3, 3], &x).add_output::<i8>(&[3, 3], &x);
    test.run();
    let x: [u8; 9] = [11, 4, 255, 1, 3, 64, 5, 9, 82];
    let mut test = OpTester::with_opset("Clip", 12);
    test.add_input::<u8>(&[3, 3], &x).add_output::<u8>(&[3, 3], &x);
    test.run();
    let x: [i64; 9] = [11, 4, i64::MAX, -1, 3, 64, -5, 9, i64::MIN];
    let mut test = OpTester::with_opset("Clip", 12);
    test.add_input::<i64>(&[3, 3], &x).add_output::<i64>(&[3, 3], &x);
    test.run();
    let x: [u64; 9] = [11, 4, u64::MAX, 1, 3, 64, 5, 9, 82];
    let mut test = OpTester::with_opset("Clip", 12);
    test.add_input::<u64>(&[3, 3], &x).add_output::<u64>(&[3, 3], &x);
    test.run();
}

#[test]
fn clip_int32_and_uint32() {
    let mut test = OpTester::with_opset("Clip", 12);
    test.add_input::<i32>(&[3, 3], &[-11, 4, 432, -1, 3, 64, -5, 9, 82]);
    test.add_input::<i32>(&[], &[-10]).add_input::<i32>(&[], &[10]);
    test.add_output::<i32>(&[3, 3], &[-10, 4, 10, -1, 3, 10, -5, 9, 10]);
    test.run();
    let mut test = OpTester::with_opset("Clip", 12);
    test.add_input::<u32>(&[3, 3], &[11, 4, 432, 1, 3, 64, 5, 9, 82]);
    test.add_input::<u32>(&[], &[4]).add_input::<u32>(&[], &[10]);
    test.add_output::<u32>(&[3, 3], &[10, 4, 10, 4, 4, 10, 5, 9, 10]);
    test.run();
}

/// Clip at opset 11 of the original's 3x3 input with `min` and, when given, `max`.
fn clip_11(x: [f32; 9], min: f32, max: Option<f32>, y: [f32; 9]) {
    let mut test = OpTester::with_opset("Clip", 11);
    test.add_input::<f32>(&[3, 3], &x).add_input::<f32>(&[], &[min]);
    if let Some(max) = max {
        test.add_input::<f32>(&[], &[max]);
    }
    test.add_output::<f32>(&[3, 3], &y);
    test.run();
}

#[test]
fn clip_11_with_inputs() {
    let x = [-1.0, 0.0, 1.0, -6.0, 0.0, 6.0, -5.4, 2.0, 6.0];
    clip_11(x, -5.0, Some(5.0), [-1.0, 0.0, 1.0, -5.0, 0.0, 5.0, -5.0, 2.0, 5.0]);
    let x = [-1.0, 0.0, 1.0, -6.0, 3.5, 6.0, -5.4, 2.0, 8.0];
    clip_11(x, 0.0, Some(6.0), [0.0, 0.0, 1.0, 0.0, 3.5, 6.0, 0.0, 2.0, 6.0]);
    clip_11(x, 0.0, None, [0.0, 0.0, 1.0, 0.0, 3.5, 6.0, 0.0, 2.0, 8.0]);
    clip_11(x, -1.0, Some(1.0), [-1.0, 0.0, 1.0, -1.0, 1.0, 1.0, -1.0, 1.0, 1.0]);
}

#[test]
fn clip_dim_with_zero() {
    let mut test = OpTester::with_opset("Clip", 11);
    test.add_input::<f32>(&[3, 0], &[])
        .add_input::<f32>(&[], &[-5.0])
        .add_input::<f32>(&[], &[5.0]);
    test.add_output::<f32>(&[3, 0], &[]);
    test.run();
    let mut test = OpTester::with_opset("Clip", 7);
    test.add_attribute_float("min", -10.0).add_attribute_float("max", 10.0);
    test.add_input::<f32>(&[3, 0], &[]).add_output::<f32>(&[3, 0], &[]);
    test.run();
}

#[test]
fn clip_refuses_a_min_that_is_not_a_scalar() {
    let mut test = OpTester::with_opset("Clip", 13);
    test.add_input::<f32>(&[2], &[1.0, 2.0]).add_input::<f32>(&[2], &[0.0, 0.0]);
    test.add_output::<f32>(&[2], &[1.0, 2.0]);
    test.run_expect_failure("min should be a scalar.");
}

// Shrink.

/// The original's Shrink cases of a signed type: default attributes, then bias 10 and lambd 2.
macro_rules! shrink_signed {
    ($ty:ty) => {{
        let mut test = OpTester::with_opset("Shrink", 9);
        test.add_attribute_float("bias", 0.0).add_attribute_float("lambd", 0.5);
        test.add_input::<$ty>(&[2, 2], &[-1 as $ty, 0 as $ty, 0 as $ty, 1 as $ty]);
        test.add_output::<$ty>(&[2, 2], &[-1 as $ty, 0 as $ty, 0 as $ty, 1 as $ty]);
        test.run();
        let mut test = OpTester::with_opset("Shrink", 9);
        test.add_attribute_float("bias", 10.0).add_attribute_float("lambd", 2.0);
        test.add_input::<$ty>(&[2, 2], &[-3 as $ty, -1 as $ty, 1 as $ty, 4 as $ty]);
        test.add_output::<$ty>(&[2, 2], &[7 as $ty, 0 as $ty, 0 as $ty, -6 as $ty]);
        test.run();
    }};
}

/// The original's Shrink cases of an unsigned type.
macro_rules! shrink_unsigned {
    ($ty:ty) => {{
        let mut test = OpTester::with_opset("Shrink", 9);
        test.add_attribute_float("bias", 0.0).add_attribute_float("lambd", 0.5);
        test.add_input::<$ty>(&[2, 2], &[0, 0, 0, 1]).add_output::<$ty>(&[2, 2], &[0, 0, 0, 1]);
        test.run();
        let mut test = OpTester::with_opset("Shrink", 9);
        test.add_attribute_float("bias", 10.0).add_attribute_float("lambd", 2.0);
        test.add_input::<$ty>(&[2, 2], &[37, 1, 1, 11]).add_output::<$ty>(&[2, 2], &[27, 0, 0, 1]);
        test.run();
    }};
}

#[test]
fn shrink_of_each_type() {
    shrink_signed!(i8);
    shrink_signed!(i16);
    shrink_signed!(i32);
    shrink_signed!(i64);
    shrink_signed!(f32);
    shrink_signed!(f64);
    shrink_unsigned!(u8);
    shrink_unsigned!(u16);
    shrink_unsigned!(u32);
    shrink_unsigned!(u64);
}

// Softmax, LogSoftmax and Hardmax.

/// The original's 60 input values of shape 3x4x5.
const INPUT_60: [f32; 60] = [
    1.0856307,
    0.99734545,
    0.2829785,
    1.5062947,
    0.5786002,
    1.6514366,
    2.4266791,
    0.42891264,
    1.2659363,
    0.8667404,
    0.6788862,
    0.09470897,
    1.4913896,
    0.638902,
    0.44398195,
    0.43435127,
    2.20593,
    2.1867862,
    1.004054,
    0.3861864,
    0.7373686,
    1.4907321,
    0.9358339,
    1.175829,
    1.2538806,
    0.6377515,
    0.9071052,
    1.4286807,
    0.14006872,
    0.8617549,
    0.25561938,
    2.798589,
    1.7715331,
    0.69987726,
    0.92746246,
    0.17363568,
    0.002845916,
    0.6882227,
    0.87953633,
    0.28362733,
    0.8053665,
    1.7276695,
    0.3908998,
    0.57380587,
    0.33858904,
    0.011830495,
    2.3923652,
    0.41291216,
    0.978736,
    2.2381434,
    1.2940853,
    1.0387882,
    1.7437122,
    0.79806274,
    0.02968323,
    1.0693159,
    0.8907064,
    1.7548862,
    1.4956441,
    1.0693927,
];

/// The reference of `op` (Softmax, LogSoftmax or Hardmax) in double over `x` of `dims`: before opset 13 over the rows
/// of the 2-D view whose rows start at `axis`, from opset 13 along `axis` alone.
fn reference(op: &str, opset: i64, x: &[f32], dims: &[usize], axis: usize) -> Vec<f32> {
    let (outer, inner) = if opset < 13 {
        (dims[..axis].iter().product::<usize>(), 1)
    } else {
        (dims[..axis].iter().product::<usize>(), dims[axis + 1..].iter().product::<usize>())
    };
    let d = if opset < 13 { dims[axis..].iter().product::<usize>() } else { dims[axis] };
    let mut y = vec![0f32; x.len()];
    for o in 0..outer {
        for i in 0..inner {
            let at = |k: usize| o * d * inner + k * inner + i;
            let row: Vec<f64> = (0..d).map(|k| f64::from(x[at(k)])).collect();
            let max = row.iter().copied().fold(f64::NEG_INFINITY, f64::max);
            let sum: f64 = row.iter().map(|v| (v - max).exp()).sum();
            let first = row.iter().position(|&v| v == max);
            for (k, &v) in row.iter().enumerate() {
                y[at(k)] = match op {
                    "Softmax" => ((v - max).exp() / sum) as f32,
                    "LogSoftmax" => (v - max - sum.ln()) as f32,
                    _ => f32::from(u8::from(first == Some(k))),
                };
            }
        }
    }
    y
}

/// Runs `op` at `opset` on `x` of `dims` with `axis` set when it is given, against the reference along `along`.
fn run_softmax(
    op: &'static str,
    opset: i64,
    x: &[f32],
    dims: &[usize],
    axis: Option<i64>,
    along: usize,
) {
    let mut test = OpTester::with_opset(op, opset);
    if let Some(axis) = axis {
        test.add_attribute_int("axis", axis);
    }
    test.add_input::<f32>(dims, x).add_output::<f32>(dims, &reference(op, opset, x, dims, along));
    test.run();
}

const SOFTMAX_FAMILY: [&str; 3] = ["Softmax", "LogSoftmax", "Hardmax"];

#[test]
fn simple_and_large_numbers() {
    let mut test = OpTester::with_opset("Softmax", 7);
    test.add_input::<f32>(&[1, 3], &[-1.0, 0.0, 1.0]);
    test.add_output::<f32>(&[1, 3], &[0.09003058, 0.24472848, 0.66524094]);
    test.run();
    let x = [0.0, 1.0, 2.0, 3.0, 10000.0, 10001.0, 10002.0, 10003.0];
    let y = [
        0.0320586,
        0.08714432,
        0.23688284,
        0.643_914_3,
        0.0320586,
        0.08714432,
        0.23688284,
        0.643_914_3,
    ];
    let mut test = OpTester::with_opset("Softmax", 7);
    test.add_input::<f32>(&[2, 4], &x).add_output::<f32>(&[2, 4], &y);
    test.run();
    for op in SOFTMAX_FAMILY {
        run_softmax(op, 7, &x, &[2, 4], None, 1);
    }
}

#[test]
fn three_and_four_dims_on_each_axis() {
    for op in SOFTMAX_FAMILY {
        for opset in [7, 12] {
            for axis in 0..3 {
                run_softmax(op, opset, &INPUT_60, &[3, 4, 5], Some(axis as i64), axis);
                run_softmax(op, opset, &INPUT_60, &[1, 3, 4, 5], Some(axis as i64 + 1), axis + 1);
            }
            run_softmax(op, opset, &INPUT_60, &[3, 4, 5], Some(-1), 2);
            run_softmax(op, opset, &INPUT_60, &[3, 4, 5], None, 1);
        }
        for opset in [13, LATEST_OPSET] {
            for axis in 0..3 {
                run_softmax(op, opset, &INPUT_60, &[3, 4, 5], Some(axis as i64), axis);
                run_softmax(op, opset, &INPUT_60, &[1, 3, 4, 5], Some(axis as i64 + 1), axis + 1);
            }
            run_softmax(op, opset, &INPUT_60, &[3, 4, 5], None, 2);
            run_softmax(op, opset, &INPUT_60, &[1, 3, 4, 5], Some(-3), 1);
        }
    }
}

#[test]
fn softmax_and_log_softmax_of_double() {
    let x: Vec<f64> = INPUT_60.iter().map(|&v| f64::from(v)).collect();
    for (op, opset, axis, along) in [("Softmax", 7, None, 1), ("LogSoftmax", 13, Some(1), 1)] {
        let y: Vec<f64> = reference(op, opset, &INPUT_60, &[3, 4, 5], along)
            .iter()
            .map(|&v| f64::from(v))
            .collect();
        let mut test = OpTester::with_opset(op, opset);
        if let Some(axis) = axis {
            test.add_attribute_int("axis", axis);
        }
        test.add_input::<f64>(&[3, 4, 5], &x).add_output::<f64>(&[3, 4, 5], &y);
        test.run();
    }
}

#[test]
fn hardmax_takes_the_first_of_equal_maxima() {
    let mut test = OpTester::with_opset("Hardmax", 13);
    test.add_input::<f32>(&[2, 4], &[3.0, 1.0, 3.0, 2.0, -1.0, -1.0, -1.0, -1.0]);
    test.add_output::<f32>(&[2, 4], &[1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0]);
    test.run();
}

#[test]
fn softmax_refuses_an_axis_outside_the_rank() {
    for opset in [7, 13] {
        let mut test = OpTester::with_opset("Softmax", opset);
        test.add_attribute_int("axis", -10);
        test.add_input::<f32>(&[1, 3], &[-1.0, 0.0, 1.0]).add_output::<f32>(&[1, 3], &[0.0; 3]);
        test.run_expect_failure("axis");
    }
}

#[test]
fn softmax_of_a_dimension_of_zero() {
    for op in SOFTMAX_FAMILY {
        let mut test = OpTester::with_opset(op, 13);
        test.add_attribute_int("axis", 0);
        test.add_input::<f32>(&[3, 0], &[]).add_output::<f32>(&[3, 0], &[]);
        test.run();
    }
}

#[test]
fn softmax_of_a_row_of_1025() {
    let mut test = OpTester::with_opset("Softmax", 13);
    test.add_input::<f32>(&[1, 1025], &[0.0; 1025]);
    test.add_output::<f32>(&[1, 1025], &[1.0 / 1025.0; 1025]);
    test.run();
}

// Every kernel of the family in import/runtime-ops.tsv, each version range at its first and last opset (7 at least,
// the first the executor loads) and each element type, with the default attributes.

/// A version range: closed, or open at its end.
type Range = (i64, Option<i64>);

const FIRST_OPSET: i64 = 7;

/// The element types of a row of the sweep.
#[derive(Clone, Copy)]
enum Types {
    /// float only.
    Float,
    /// float and double.
    Floats,
    /// float, double, int8 and int32 (Relu from 14).
    Relu14,
    /// The types of Clip from 12.
    Clip12,
    /// Every numeric type (Shrink).
    Numeric,
}

const ROWS: &[(&str, &[Range], Types)] = &[
    ("Elu", &[(6, Some(21)), (22, None)], Types::Float),
    ("HardSigmoid", &[(6, Some(21)), (22, None)], Types::Float),
    ("LeakyRelu", &[(6, Some(15)), (16, None)], Types::Float),
    ("Relu", &[(6, Some(12)), (13, Some(13))], Types::Floats),
    ("Relu", &[(14, None)], Types::Relu14),
    ("Selu", &[(6, Some(21)), (22, None)], Types::Float),
    ("Sigmoid", &[(6, Some(12)), (13, None)], Types::Floats),
    ("Softplus", &[(1, Some(21)), (22, None)], Types::Float),
    ("Softsign", &[(1, Some(21)), (22, None)], Types::Float),
    ("ThresholdedRelu", &[(1, Some(9)), (10, Some(21)), (22, None)], Types::Float),
    ("Celu", &[(12, None)], Types::Float),
    ("Gelu", &[(20, None)], Types::Float),
    ("Clip", &[(6, Some(10)), (11, Some(11))], Types::Float),
    ("Clip", &[(12, Some(12)), (13, None)], Types::Clip12),
    ("Shrink", &[(9, None)], Types::Numeric),
    ("Softmax", &[(1, Some(10)), (11, Some(12)), (13, None)], Types::Floats),
    ("LogSoftmax", &[(1, Some(10)), (11, Some(12)), (13, None)], Types::Floats),
    ("Hardmax", &[(1, Some(10)), (11, Some(12)), (13, None)], Types::Float),
];

/// The value of element-wise `op` at `x` with its default attributes.
fn element_reference(op: &str, x: f64) -> f64 {
    // The defaults of Selu's attributes, floats of 32 bits.
    let selu_alpha = f64::from(1.673_263_2_f32);
    let selu_gamma = f64::from(1.050_701_f32);
    match op {
        "Elu" | "Celu" => {
            if x >= 0.0 {
                x
            } else {
                x.exp() - 1.0
            }
        }
        "HardSigmoid" => (0.2 * x + 0.5).clamp(0.0, 1.0),
        "LeakyRelu" => {
            if x >= 0.0 {
                x
            } else {
                0.01 * x
            }
        }
        "Relu" | "Clip" => x.max(0.0),
        "Selu" => {
            if x > 0.0 {
                selu_gamma * x
            } else {
                selu_gamma * selu_alpha * (x.exp() - 1.0)
            }
        }
        "Sigmoid" => 1.0 / (1.0 + (-x).exp()),
        "Softplus" => x.exp().ln_1p(),
        "Softsign" => x / (1.0 + x.abs()),
        "ThresholdedRelu" => {
            if x > 1.0 {
                x
            } else {
                0.0
            }
        }
        "Gelu" => 0.5 * x * (1.0 + erf(x * std::f64::consts::FRAC_1_SQRT_2)),
        "Shrink" => {
            // With bias 0 an element beyond lambd on either side keeps its value.
            if x.abs() > 0.5 { x } else { 0.0 }
        }
        other => panic!("{other} has no element-wise reference"),
    }
}

/// Runs element-wise `op` at `opset` over float or double samples; Clip takes 0 as its minimum.
fn sweep_float<T: Element>(op: &'static str, opset: i64, of: fn(f64) -> T) {
    let samples = [-2.5, -0.75, -0.25, 0.0, 0.25, 0.75, 2.5];
    let x: Vec<T> = samples.iter().map(|&v| of(v)).collect();
    let y: Vec<T> = samples.iter().map(|&v| of(element_reference(op, v))).collect();
    let mut test = OpTester::with_opset(op, opset);
    test.add_input::<T>(&[x.len()], &x);
    if op == "Clip" {
        if opset < 11 {
            test.add_attribute_float("min", 0.0);
        } else {
            test.add_input::<T>(&[], &[of(0.0)]);
        }
    }
    test.add_output::<T>(&[y.len()], &y);
    test.run();
}

/// Runs `op` (Relu, Clip with 0 as its minimum, or Shrink) at `opset` over integer samples.
macro_rules! sweep_integer {
    ($op:expr, $opset:expr, $ty:ty) => {{
        let of = |v: u8| <$ty>::try_from(v).expect("sample of the type");
        let x: Vec<$ty> = [0u8, 1, 2, 100].into_iter().map(of).collect();
        let mut test = OpTester::with_opset($op, $opset);
        test.add_input::<$ty>(&[4], &x);
        if $op == "Clip" {
            test.add_input::<$ty>(&[], &[of(1)]);
        }
        let y: Vec<$ty> = match $op {
            "Clip" => x.iter().map(|&v| v.max(of(1))).collect(),
            _ => x.clone(),
        };
        test.add_output::<$ty>(&[4], &y);
        test.run();
    }};
}

fn sweep(op: &'static str, opset: i64, types: Types) {
    let softmax = matches!(op, "Softmax" | "LogSoftmax" | "Hardmax");
    let floats = |double: bool| {
        if softmax {
            let x = [0.5f32, -1.0, 2.0, 0.25, 0.0, 3.0];
            let y = reference(op, opset, &x, &[2, 3], 1);
            if double {
                let mut test = OpTester::with_opset(op, opset);
                test.add_input::<f64>(&[2, 3], &x.map(f64::from));
                test.add_output::<f64>(
                    &[2, 3],
                    &y.iter().map(|&v| f64::from(v)).collect::<Vec<_>>(),
                );
                test.run();
            } else {
                let mut test = OpTester::with_opset(op, opset);
                test.add_input::<f32>(&[2, 3], &x).add_output::<f32>(&[2, 3], &y);
                test.run();
            }
        } else if double {
            sweep_float::<f64>(op, opset, |v| v);
        } else {
            sweep_float::<f32>(op, opset, |v| v as f32);
        }
    };
    match types {
        Types::Float => floats(false),
        Types::Floats => {
            floats(false);
            floats(true);
        }
        Types::Relu14 => {
            floats(false);
            floats(true);
            sweep_integer!(op, opset, i8);
            sweep_integer!(op, opset, i32);
        }
        Types::Clip12 => {
            floats(false);
            floats(true);
            sweep_integer!(op, opset, i8);
            sweep_integer!(op, opset, u8);
            sweep_integer!(op, opset, i32);
            sweep_integer!(op, opset, u32);
            sweep_integer!(op, opset, i64);
            sweep_integer!(op, opset, u64);
        }
        Types::Numeric => {
            floats(false);
            floats(true);
            sweep_integer!(op, opset, i8);
            sweep_integer!(op, opset, i16);
            sweep_integer!(op, opset, i32);
            sweep_integer!(op, opset, i64);
            sweep_integer!(op, opset, u8);
            sweep_integer!(op, opset, u16);
            sweep_integer!(op, opset, u32);
            sweep_integer!(op, opset, u64);
        }
    }
}

#[test]
fn every_kernel_of_the_family_runs_at_the_first_and_last_opset_of_its_range_for_each_type() {
    for &(op, ranges, types) in ROWS {
        for &(start, end) in ranges {
            let end = end.unwrap_or(LATEST_OPSET);
            for opset in [start.max(FIRST_OPSET), end] {
                sweep(op, opset, types);
            }
        }
    }
}

// Not in the original's tests: the split of the work over the job's threads.

#[test]
fn the_work_is_split_over_the_threads_of_the_job() {
    let x: Vec<f32> = (0..10_000).map(|i| i as f32 - 5000.0).collect();
    let y: Vec<f32> = x.iter().map(|v| v.max(0.0)).collect();
    let mut test = OpTester::with_opset("Relu", LATEST_OPSET);
    test.set_threads(3);
    test.add_input::<f32>(&[x.len()], &x).add_output::<f32>(&[y.len()], &y);
    test.run();
    assert!(test.tasks_run() > 1);
}
