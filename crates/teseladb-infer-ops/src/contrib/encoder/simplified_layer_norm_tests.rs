// Origin: c3301fbfbf8bdca38ea8461502e95f9ba92065b835c801b2467a7e8222f1a466
//! The tests of SimplifiedLayerNormalization and of the LayerNormalization kernel of the original's own registration
//! (026 T261), translated from the original's `test/contrib_ops/layer_norm_test.cc`. The original runs them on its GPU
//! providers and compares their outputs with those of its CPU kernel on random inputs in `[-10, 10)`; here the CPU
//! kernel is the one under test, so its outputs are compared, with the same tolerances (the `1e-4` absolute and
//! relative of the original's comparison), with the operator's definition computed in `f64` on the same inputs. The
//! original draws with a seed of the process; the seed here is fixed.

use crate::tests::miri_sample::size;
use crate::tests::support::{OpTester, RandomValueGenerator};

const EPSILON_DEFAULT: f32 = 1e-5;
const RANDOM_DATA_MIN: f32 = -10.0;
const RANDOM_DATA_MAX: f32 = 10.0;
const SIMPLIFIED_LAYER_NORM_OP: &str = "SimplifiedLayerNormalization";
const LAYER_NORM_OP: &str = "LayerNormalization";
/// The opset of the original's `TestLayerNorm` unless the test names one.
const DEFAULT_OPSET: i64 = 9;
/// The absolute and relative tolerance of the original's comparison with its CPU kernel.
const TOLERANCE: f64 = 1e-4;
/// The seed of the inputs.
const SEED: u32 = 0;

/// The original's `TestLayerNorm` options.
struct Case<'a> {
    x_dims: &'a [usize],
    op: &'static str,
    epsilon: f32,
    axis: i64,
    keep_dims: i64,
    no_bias: bool,
    opset: i64,
}

impl<'a> Case<'a> {
    fn new(x_dims: &'a [usize], op: &'static str) -> Case<'a> {
        Case {
            x_dims,
            op,
            epsilon: EPSILON_DEFAULT,
            axis: -1,
            keep_dims: 1,
            no_bias: false,
            opset: DEFAULT_OPSET,
        }
    }
}

/// The outputs the operator's definition gives, in `f64`: the output, then the mean and the inverse of the deviation
/// of each row.
fn reference(
    x: &[f32],
    scale: &[f32],
    bias: Option<&[f32]>,
    norm_size: usize,
    epsilon: f32,
    simplified: bool,
) -> (Vec<f32>, Vec<f32>, Vec<f32>) {
    let mut y = Vec::with_capacity(x.len());
    let (mut means, mut inv_std_devs) = (Vec::new(), Vec::new());
    for row in x.chunks(norm_size) {
        let n = norm_size as f64;
        let mean =
            if simplified { 0.0 } else { row.iter().map(|&v| f64::from(v)).sum::<f64>() / n };
        let variance = row.iter().map(|&v| (f64::from(v) - mean).powi(2)).sum::<f64>() / n;
        let inv = 1.0 / (variance + f64::from(epsilon)).sqrt();
        for (i, &v) in row.iter().enumerate() {
            let b = bias.map_or(0.0, |b| f64::from(b[i]));
            y.push(((f64::from(v) - mean) * inv * f64::from(scale[i]) + b) as f32);
        }
        means.push(mean as f32);
        inv_std_devs.push(inv as f32);
    }
    (y, means, inv_std_devs)
}

/// Under Miri, the most rows of a case in each dimension before the axis.
const MIRI_ROWS: usize = 2;
/// Under Miri, the most elements of a normalized row in each dimension from the axis.
const MIRI_ROW_ELEMENTS: usize = 64;

/// The original's `TestLayerNorm`. Under Miri the case keeps its rank and axis on a few short rows
/// ([`MIRI_ROWS`], [`MIRI_ROW_ELEMENTS`]).
fn test_layer_norm(c: &Case<'_>) {
    let rank = c.x_dims.len();
    let axis = usize::try_from(if c.axis < 0 { c.axis + rank as i64 } else { c.axis })
        .expect("axis of the test");
    let x_dims: Vec<usize> = c
        .x_dims
        .iter()
        .enumerate()
        .map(|(i, &d)| size(d, d.min(if i < axis { MIRI_ROWS } else { MIRI_ROW_ELEMENTS })))
        .collect();
    let (n_dims, m_dims) = x_dims.split_at(axis);
    let mut n_and_ones_dims = n_dims.to_vec();
    n_and_ones_dims.resize(rank, 1);
    assert_ne!(c.keep_dims, 0);
    let simplified = c.op == SIMPLIFIED_LAYER_NORM_OP;

    let mut test = OpTester::with_opset(c.op, c.opset);
    test.add_attribute_int("axis", c.axis);
    test.add_attribute_int("keep_dims", c.keep_dims);
    test.add_attribute_float("epsilon", c.epsilon);

    let mut random = RandomValueGenerator::new(SEED);
    let x = random.uniform(x_dims.iter().product(), RANDOM_DATA_MIN, RANDOM_DATA_MAX);
    let m_size = m_dims.iter().product();
    let scale = random.uniform(m_size, RANDOM_DATA_MIN, RANDOM_DATA_MAX);
    let bias = random.uniform(m_size, RANDOM_DATA_MIN, RANDOM_DATA_MAX);
    let with_bias = !simplified && !c.no_bias;

    test.add_input::<f32>(&x_dims, &x);
    test.add_input_initializer::<f32>(m_dims, &scale, true);
    if with_bias {
        test.add_input_initializer::<f32>(m_dims, &bias, true);
    }
    let (y, means, inv_std_devs) =
        reference(&x, &scale, with_bias.then_some(&bias[..]), m_size, c.epsilon, simplified);
    test.add_output::<f32>(&x_dims, &y);
    if !simplified {
        test.add_output::<f32>(&n_and_ones_dims, &means);
    }
    test.add_output::<f32>(&n_and_ones_dims, &inv_std_devs);
    test.set_output_abs_err(TOLERANCE).set_output_rel_err(TOLERANCE);
    test.run();
}

// CudaKernelTest.LayerNorm_NullInput
#[test]
fn layer_norm_null_input() {
    test_layer_norm(&Case::new(&[0, 20, 128], LAYER_NORM_OP));
}

// CudaKernelTest.LayerNorm_SmallSizeTensor
#[test]
fn layer_norm_small_size_tensor() {
    test_layer_norm(&Case::new(&[4, 20, 128], LAYER_NORM_OP));
}

// CudaKernelTest.LayerNorm_SmallSizeTensor_IntermediateAxis
#[test]
fn layer_norm_small_size_tensor_intermediate_axis() {
    test_layer_norm(&Case { axis: -2, ..Case::new(&[4, 20, 8, 16], LAYER_NORM_OP) });
}

// CudaKernelTest.LayerNorm_MidSizeTensor
#[test]
fn layer_norm_mid_size_tensor() {
    test_layer_norm(&Case::new(&[8, 80, 768], LAYER_NORM_OP));
}

// CudaKernelTest.LayerNorm_LargeSizeTensor
#[test]
fn layer_norm_large_size_tensor() {
    test_layer_norm(&Case::new(&[16, 512, 1024], LAYER_NORM_OP));
}

// CudaKernelTest.LayerNorm_4KTensor
#[test]
fn layer_norm_4k_tensor() {
    test_layer_norm(&Case::new(&[3, 10, 4096], LAYER_NORM_OP));
}

// CudaKernelTest.LayerNorm_8KTensor
#[test]
fn layer_norm_8k_tensor() {
    test_layer_norm(&Case::new(&[3, 10, 8192], LAYER_NORM_OP));
}

// CudaKernelTest.LayerNorm_MidSizeTensor_NoBias
#[test]
fn layer_norm_mid_size_tensor_no_bias() {
    test_layer_norm(&Case { no_bias: true, ..Case::new(&[8, 80, 768], LAYER_NORM_OP) });
}

// CudaKernelTest.SimplifiedLayerNorm_SmallSizeTensor
#[test]
fn simplified_layer_norm_small_size_tensor() {
    test_layer_norm(&Case::new(&[4, 20, 128], SIMPLIFIED_LAYER_NORM_OP));
}

// CudaKernelTest.SimplifiedLayerNorm_SmallSizeTensor_IntermediateAxis
#[test]
fn simplified_layer_norm_small_size_tensor_intermediate_axis() {
    test_layer_norm(&Case { axis: -2, ..Case::new(&[4, 20, 8, 16], SIMPLIFIED_LAYER_NORM_OP) });
}

// CudaKernelTest.SimplifiedLayerNorm_MidSizeTensor
#[test]
fn simplified_layer_norm_mid_size_tensor() {
    test_layer_norm(&Case::new(&[8, 80, 768], SIMPLIFIED_LAYER_NORM_OP));
}

// CudaKernelTest.SimplifiedLayerNorm_LargeSizeTensor
#[test]
fn simplified_layer_norm_large_size_tensor() {
    test_layer_norm(&Case::new(&[16, 512, 1024], SIMPLIFIED_LAYER_NORM_OP));
}

// CudaKernelTest.LayerNorm_SmallSizeTensor_Opset17
#[test]
fn layer_norm_small_size_tensor_opset17() {
    test_layer_norm(&Case { opset: 17, ..Case::new(&[4, 20, 128], LAYER_NORM_OP) });
}
