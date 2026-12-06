//! Tests of our own for the fused kernels (026 T264): the paths the original's tests leave out or check with
//! tolerances a wrong path could pass, against plain references in double. FusedGemm, which the original tests only in
//! its graph optimizer, with each activation and its parameters; FusedConv with each fused activation, a sum input,
//! groups, padding and strides, on the two- and four-axis paths; BiasGelu, FastGelu and QuickGelu split over several
//! threads; and the original's refusals.

use teseladb_infer::model::AttrValue;
use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::tests::support::{OpTester, erf, uniform};

/// The activations of a fused product or convolution, in double.
#[derive(Clone, Copy)]
enum Act {
    Relu,
    LeakyRelu(f64),
    Tanh,
    Sigmoid,
    HardSigmoid(f64, f64),
    Clip(f64, f64),
    ScaledTanh(f64, f64),
    Elu(f64),
}

impl Act {
    fn apply(self, x: f64) -> f64 {
        match self {
            Act::Relu => x.max(0.0),
            Act::LeakyRelu(a) => {
                if x >= 0.0 {
                    x
                } else {
                    a * x
                }
            }
            Act::Tanh => x.tanh(),
            Act::Sigmoid => 1.0 / (1.0 + (-x).exp()),
            Act::HardSigmoid(a, b) => (a * x + b).clamp(0.0, 1.0),
            Act::Clip(low, high) => x.clamp(low, high),
            Act::ScaledTanh(a, b) => a * (b * x).tanh(),
            Act::Elu(a) => {
                if x >= 0.0 {
                    x
                } else {
                    a * (x.exp() - 1.0)
                }
            }
        }
    }
}

fn to_f64(values: &[f32]) -> Vec<f64> {
    values.iter().map(|&v| f64::from(v)).collect()
}

fn to_f32(values: &[f64]) -> Vec<f32> {
    values.iter().map(|&v| v as f32).collect()
}

/// `alpha * op(A) * op(B) + beta * C` with C a row of N, then `act`, in double.
fn gemm_reference(
    a: &[f32],
    b: &[f32],
    c: &[f32],
    (m, n, k): (usize, usize, usize),
    trans_b: bool,
    (alpha, beta): (f64, f64),
    act: Act,
) -> Vec<f32> {
    let (a, b, c) = (to_f64(a), to_f64(b), to_f64(c));
    let mut y = vec![0.0f64; m * n];
    for i in 0..m {
        for j in 0..n {
            let dot: f64 = (0..k)
                .map(|p| a[i * k + p] * if trans_b { b[j * k + p] } else { b[p * n + j] })
                .sum();
            y[i * n + j] = act.apply(alpha * dot + beta * c[j]);
        }
    }
    to_f32(&y)
}

/// A FusedGemm of `kind` with float `params` as `activation_<name>` attributes.
fn fused_gemm(kind: &str, params: &[(&str, f32)], trans_b: bool) -> OpTester {
    let mut test = OpTester::with_domain("FusedGemm", 1, ONNX_DOMAIN_CONTRIB);
    test.add_attribute_string("activation", kind);
    for &(name, value) in params {
        test.add_attribute_float(&format!("activation_{name}"), value);
    }
    test.add_attribute_int("transB", i64::from(trans_b));
    test.add_attribute_float("alpha", 0.5);
    test.add_attribute_float("beta", 2.0);
    test
}

#[test]
fn fused_gemm_is_gemm_then_its_activation() {
    let (m, n, k) = (3, 5, 4);
    let a = uniform(1, m * k, -2.0, 2.0);
    let b = uniform(2, k * n, -2.0, 2.0);
    let c = uniform(3, n, -1.0, 1.0);
    let cases: [(&str, &[(&str, f32)], Act); 8] = [
        ("Relu", &[], Act::Relu),
        ("LeakyRelu", &[("alpha", 0.1)], Act::LeakyRelu(0.1)),
        ("Tanh", &[], Act::Tanh),
        ("Sigmoid", &[], Act::Sigmoid),
        ("HardSigmoid", &[("alpha", 0.2), ("beta", 0.5)], Act::HardSigmoid(0.2, 0.5)),
        ("ScaledTanh", &[("alpha", 2.0), ("beta", 1.5)], Act::ScaledTanh(2.0, 1.5)),
        ("Elu", &[("alpha", 0.7)], Act::Elu(0.7)),
        ("ThresholdedRelu", &[("alpha", 0.0)], Act::Relu),
    ];
    for (kind, params, act) in cases {
        for (trans_b, b_weight) in [(false, false), (true, false), (false, true)] {
            let b_data: Vec<f32> = if trans_b {
                (0..n * k).map(|i| b[(i % k) * n + i / k]).collect()
            } else {
                b.clone()
            };
            let b_dims = if trans_b { [n, k] } else { [k, n] };
            let expected = gemm_reference(&a, &b_data, &c, (m, n, k), trans_b, (0.5, 2.0), act);
            let mut test = fused_gemm(kind, params, trans_b);
            test.add_input::<f32>(&[m, k], &a);
            test.add_input_initializer::<f32>(&b_dims, &b_data, b_weight);
            test.add_input::<f32>(&[n], &c);
            test.add_output::<f32>(&[m, n], &expected);
            test.run();
        }
    }
}

#[test]
fn fused_gemm_refuses_an_unknown_activation_and_a_missing_parameter() {
    let mut test = fused_gemm("Gelu", &[], false);
    test.add_input::<f32>(&[1, 1], &[1.0]);
    test.add_input::<f32>(&[1, 1], &[1.0]);
    test.add_output::<f32>(&[1, 1], &[0.0]);
    test.run_expect_failure("unknown kernel type");
    let mut test = fused_gemm("LeakyRelu", &[], false);
    test.add_input::<f32>(&[1, 1], &[1.0]);
    test.add_input::<f32>(&[1, 1], &[1.0]);
    test.add_output::<f32>(&[1, 1], &[0.0]);
    test.run_expect_failure("No attribute with name:'alpha'is defined.");
}

/// The geometry of a plain convolution: spatial axes of the input and the kernel, padding at the start and the end,
/// strides, dilations and groups.
struct ConvCase<'a> {
    x_dims: &'a [usize],
    w_dims: &'a [usize],
    pads: &'a [usize],
    strides: &'a [usize],
    dilations: &'a [usize],
    group: usize,
}

impl ConvCase<'_> {
    fn spatial(&self) -> usize {
        self.x_dims.len() - 2
    }

    fn output_dims(&self) -> Vec<usize> {
        let r = self.spatial();
        let mut dims = vec![self.x_dims[0], self.w_dims[0]];
        for d in 0..r {
            let span = self.dilations[d] * (self.w_dims[2 + d] - 1) + 1;
            dims.push(
                (self.x_dims[2 + d] + self.pads[d] + self.pads[r + d] - span) / self.strides[d] + 1,
            );
        }
        dims
    }

    /// The convolution with bias, sum and activation, in double.
    fn reference(&self, x: &[f32], w: &[f32], b: &[f32], z: &[f32], act: Act) -> Vec<f32> {
        let r = self.spatial();
        let y_dims = self.output_dims();
        let (channels, filters) = (self.x_dims[1], self.w_dims[0]);
        let (cg, fg) = (channels / self.group, filters / self.group);
        let out_size: usize = y_dims[2..].iter().product();
        let kernel_size: usize = self.w_dims[2..].iter().product();
        let in_size: usize = self.x_dims[2..].iter().product();
        let index = |pos: &[usize], dims: &[usize]| {
            pos.iter().zip(dims).fold(0, |acc, (&p, &d)| acc * d + p)
        };
        let unravel = |mut i: usize, dims: &[usize]| {
            let mut pos = vec![0; dims.len()];
            for d in (0..dims.len()).rev() {
                pos[d] = i % dims[d];
                i /= dims[d];
            }
            pos
        };
        let mut y = vec![0.0f64; y_dims.iter().product()];
        for n in 0..self.x_dims[0] {
            for f in 0..filters {
                let g = f / fg;
                for o in 0..out_size {
                    let opos = unravel(o, &y_dims[2..]);
                    let mut sum = b.get(f).map_or(0.0, |&v| f64::from(v));
                    for c in 0..cg {
                        for kk in 0..kernel_size {
                            let kpos = unravel(kk, &self.w_dims[2..]);
                            let mut ipos = vec![0usize; r];
                            let inside = (0..r).all(|d| {
                                let p = (opos[d] * self.strides[d] + kpos[d] * self.dilations[d])
                                    as i64
                                    - self.pads[d] as i64;
                                ipos[d] = p.max(0) as usize;
                                p >= 0 && (p as usize) < self.x_dims[2 + d]
                            });
                            if inside {
                                let xi = (n * channels + g * cg + c) * in_size
                                    + index(&ipos, &self.x_dims[2..]);
                                let wi = (f * cg + c) * kernel_size + kk;
                                sum += f64::from(x[xi]) * f64::from(w[wi]);
                            }
                        }
                    }
                    let yi = (n * filters + f) * out_size + o;
                    let add = z.get(yi).map_or(0.0, |&v| f64::from(v));
                    y[yi] = act.apply(sum + add);
                }
            }
        }
        to_f32(&y)
    }
}

/// A FusedConv of the case with `activation` and its parameters.
fn fused_conv(case: &ConvCase<'_>, activation: &str, params: &[f32]) -> OpTester {
    let to_i64 = |v: &[usize]| v.iter().map(|&d| d as i64).collect::<Vec<_>>();
    let mut test = OpTester::with_domain("FusedConv", 1, ONNX_DOMAIN_CONTRIB);
    test.add_attribute_int("group", case.group as i64);
    test.add_attribute_ints("kernel_shape", &to_i64(&case.w_dims[2..]));
    test.add_attribute_ints("pads", &to_i64(case.pads));
    test.add_attribute_ints("strides", &to_i64(case.strides));
    test.add_attribute_ints("dilations", &to_i64(case.dilations));
    test.add_attribute_string("activation", activation);
    if !params.is_empty() {
        test.add_attribute("activation_params", AttrValue::Floats(params.to_vec()));
    }
    test
}

/// The activations the original fuses into a convolution, with their parameters.
const CONV_ACTIVATIONS: [(&str, &[f32], Act); 6] = [
    ("Relu", &[], Act::Relu),
    ("LeakyRelu", &[0.1], Act::LeakyRelu(0.1)),
    ("Tanh", &[], Act::Tanh),
    ("Sigmoid", &[], Act::Sigmoid),
    ("Clip", &[-0.5, 0.75], Act::Clip(-0.5, 0.75)),
    ("HardSigmoid", &[0.2, 0.5], Act::HardSigmoid(0.2, 0.5)),
];

fn check_conv(case: &ConvCase<'_>, seed: u64) {
    let x = uniform(seed, case.x_dims.iter().product(), -1.0, 1.0);
    let w = uniform(seed + 1, case.w_dims.iter().product(), -1.0, 1.0);
    let b = uniform(seed + 2, case.w_dims[0], -0.5, 0.5);
    let y_dims = case.output_dims();
    let z = uniform(seed + 3, y_dims.iter().product(), -1.0, 1.0);
    for (activation, params, act) in CONV_ACTIVATIONS {
        for with_sum in [false, true] {
            let sum: &[f32] = if with_sum { &z } else { &[] };
            let expected = case.reference(&x, &w, &b, sum, act);
            let mut test = fused_conv(case, activation, params);
            test.add_input::<f32>(case.x_dims, &x);
            test.add_input::<f32>(case.w_dims, &w);
            test.add_input::<f32>(&[case.w_dims[0]], &b);
            if with_sum {
                test.add_input::<f32>(&y_dims, &z);
            }
            test.add_output::<f32>(&y_dims, &expected);
            test.run();
        }
    }
}

#[test]
fn fused_conv_of_two_axes_with_groups_padding_and_strides_is_the_plain_convolution() {
    check_conv(
        &ConvCase {
            x_dims: &[2, 4, 5, 6],
            w_dims: &[6, 2, 3, 2],
            pads: &[1, 0, 1, 1],
            strides: &[2, 1],
            dilations: &[1, 2],
            group: 2,
        },
        10,
    );
}

#[test]
fn fused_conv_of_four_axes_is_the_plain_convolution() {
    // Four spatial axes take the original's loop of columns and products, not the convolution of the math library.
    check_conv(
        &ConvCase {
            x_dims: &[1, 2, 3, 3, 2, 3],
            w_dims: &[2, 2, 2, 2, 1, 2],
            pads: &[1, 0, 0, 0, 0, 1, 0, 1],
            strides: &[1, 2, 1, 1],
            dilations: &[1, 1, 1, 1],
            group: 1,
        },
        20,
    );
}

#[test]
fn fused_conv_refuses_what_the_original_refuses() {
    let case = ConvCase {
        x_dims: &[1, 1, 3, 3],
        w_dims: &[1, 1, 2, 2],
        pads: &[0, 0, 0, 0],
        strides: &[1, 1],
        dilations: &[1, 1],
        group: 1,
    };
    let run = |activation: &str, params: &[f32], z_dims: Option<&[usize]>, expected: &str| {
        let mut test = fused_conv(&case, activation, params);
        test.add_input::<f32>(&[1, 1, 3, 3], &[1.0; 9]);
        test.add_input::<f32>(&[1, 1, 2, 2], &[1.0; 4]);
        if let Some(z_dims) = z_dims {
            test.add_input::<f32>(&[1], &[0.0]);
            test.add_input::<f32>(z_dims, &vec![0.0; z_dims.iter().product()]);
        }
        test.add_output::<f32>(&[1, 1, 2, 2], &[4.0; 4]);
        test.run_expect_failure(expected);
    };
    run("Elu", &[], None, "unimplemented activation: Elu");
    run("LeakyRelu", &[0.1, 0.2], None, "activation_params count mismatch");
    run("Relu", &[], Some(&[1, 1, 2, 3]), "output and sum shape must match");
}

/// GELU with the error function in double.
fn gelu(x: f64) -> f64 {
    0.5 * x * (1.0 + erf(x * std::f64::consts::FRAC_1_SQRT_2))
}

/// GELU with the hyperbolic tangent in double.
fn fast_gelu(x: f64) -> f64 {
    0.5 * x * (1.0 + ((2.0 / std::f64::consts::PI).sqrt() * (x + 0.044715 * x * x * x)).tanh())
}

/// The rows of `hidden` of more than one stretch of the original, over four threads: with a bias the original
/// hands one task per row to `TryBatchParallelFor` (`bert/bias_gelu.cc:84-95`), 3 batches; without one, and in
/// QuickGelu, tasks of 4,096 elements (`bert/bias_gelu.cc:49-70`, `cpu/activations.h:71-99`), 2 for 6,999.
const ROWS: usize = 3;
const HIDDEN: usize = 2333;
const THREADS: usize = 4;

#[test]
fn bias_gelu_and_fast_gelu_split_over_threads_are_the_reference() {
    let x = uniform(30, ROWS * HIDDEN, -4.0, 4.0);
    let bias = uniform(31, HIDDEN, -1.0, 1.0);
    let cases: [(&str, fn(f64) -> f64); 2] = [("BiasGelu", gelu), ("FastGelu", fast_gelu)];
    for (op, f) in cases {
        let expected: Vec<f32> = x
            .iter()
            .enumerate()
            .map(|(i, &v)| f(f64::from(v) + f64::from(bias[i % HIDDEN])) as f32)
            .collect();
        let mut test = OpTester::with_domain(op, 1, ONNX_DOMAIN_CONTRIB);
        test.set_threads(THREADS);
        test.add_input::<f32>(&[ROWS, HIDDEN], &x);
        test.add_input::<f32>(&[HIDDEN], &bias);
        test.add_output::<f32>(&[ROWS, HIDDEN], &expected);
        test.run();
        assert_eq!(test.tasks_run(), ROWS, "{op}: one batch per row");
    }
    let expected: Vec<f32> = x.iter().map(|&v| fast_gelu(f64::from(v)) as f32).collect();
    let mut test = OpTester::with_domain("FastGelu", 1, ONNX_DOMAIN_CONTRIB);
    test.set_threads(THREADS);
    test.add_input::<f32>(&[ROWS, HIDDEN], &x);
    test.add_output::<f32>(&[ROWS, HIDDEN], &expected);
    test.run();
    assert_eq!(test.tasks_run(), 2, "FastGelu without bias: two stretches of 4,096");
}

#[test]
fn quick_gelu_split_over_threads_is_the_reference() {
    let x = uniform(40, ROWS * HIDDEN, -8.0, 8.0);
    for alpha in [1.702f32, 1.0, -0.5] {
        let a = f64::from(alpha);
        let expected: Vec<f32> = x
            .iter()
            .map(|&v| {
                let v = f64::from(v);
                (v / (1.0 + (-a * v).exp())) as f32
            })
            .collect();
        let mut test = OpTester::with_domain("QuickGelu", 1, ONNX_DOMAIN_CONTRIB);
        test.set_threads(THREADS);
        test.add_attribute_float("alpha", alpha);
        test.add_input::<f32>(&[ROWS * HIDDEN], &x);
        test.add_output::<f32>(&[ROWS * HIDDEN], &expected);
        test.run();
        assert_eq!(test.tasks_run(), 2, "QuickGelu: two stretches of 4,096");
    }
}

#[test]
fn bias_gelu_refuses_a_bias_that_is_not_the_last_dimension() {
    let mut test = OpTester::with_domain("BiasGelu", 1, ONNX_DOMAIN_CONTRIB);
    test.add_input::<f32>(&[2, 3], &[0.0; 6]);
    test.add_input::<f32>(&[2], &[0.0; 2]);
    test.add_output::<f32>(&[2, 3], &[0.0; 6]);
    test.run_expect_failure(
        "Input 1 dimension 0 should have same length as the last dimension of input 0",
    );
}
