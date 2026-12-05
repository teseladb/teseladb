// Origin: a81cf36c5bb1269d5a820cb145048506c5ba4ca5431dec461d7e21456e9df678
//! The tests of SkipLayerNormalization and SkipSimplifiedLayerNormalization (026 T261), translated from the
//! original's `test/contrib_ops/skiplayernorm_op_test.cc`. Each test of float runs in double too, the other type the
//! original registers. The original runs its 16-bit float tests only on GPU providers; the two of
//! SkipSimplifiedLayerNormalization, the only ones of that operator besides a check of the bias, run here in float with
//! the 0.01 tolerance the original gives them, and the checks of the shapes of packed 16-bit weights run with float
//! weights, which go through the same checks.

use teseladb_infer::tensor::Element;
use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::tests::support::OpTester;

/// The epsilon of the original's tests.
const EPSILON: f32 = 1e-12;
const SKIP_LAYER_NORM: &str = "SkipLayerNormalization";
const SKIP_SIMPLIFIED_LAYER_NORM: &str = "SkipSimplifiedLayerNormalization";

/// A test's data and options, as the original's `RunOneTest` takes them.
#[derive(Default)]
struct Case<'a> {
    input: &'a [f64],
    skip: &'a [f64],
    gamma: &'a [f64],
    beta: &'a [f64],
    bias: &'a [f64],
    output: &'a [f64],
    sum_output: &'a [f64],
    epsilon: f32,
    batch_size: usize,
    sequence_length: usize,
    hidden_size: usize,
    no_beta: bool,
    simplified: bool,
    use_token_count: bool,
    broadcast_skip: bool,
    no_batch_size: bool,
    /// The absolute tolerance of a test the original runs in 16-bit floats.
    abs_err: Option<f64>,
}

/// A float in the element type of the run.
trait Float: Element {
    fn of(v: f32) -> Self;
}

impl Float for f32 {
    fn of(v: f32) -> f32 {
        v
    }
}

impl Float for f64 {
    fn of(v: f32) -> f64 {
        f64::from(v)
    }
}

/// The original's data, kept in `std::vector<float>`: each value is a float (the long decimals of its source are
/// written here as the shortest decimal of the same float), then in the element type of the run.
fn values<T: Float>(v: &[f64]) -> Vec<T> {
    v.iter().map(|&x| T::of(x as f32)).collect()
}

/// The original's `RunOneTest` on the CPU, with elements of `T`.
fn run_one<T: Float>(c: &Case<'_>) {
    let (b, s, h) = (c.batch_size, c.sequence_length, c.hidden_size);
    let mut input_dims = vec![b, s, h];
    let mut skip_dims = input_dims.clone();
    if c.use_token_count {
        input_dims = vec![b * s, h];
        skip_dims = input_dims.clone();
    }
    if c.broadcast_skip {
        skip_dims = vec![1, s, h];
    }
    if c.no_batch_size {
        skip_dims = vec![s, h];
    }
    let op = if c.simplified { SKIP_SIMPLIFIED_LAYER_NORM } else { SKIP_LAYER_NORM };
    let mut test = OpTester::with_domain(op, 1, ONNX_DOMAIN_CONTRIB);
    test.add_input::<T>(&input_dims, &values(c.input));
    test.add_input::<T>(&skip_dims, &values(c.skip));
    test.add_input::<T>(&[h], &values(c.gamma));
    if !c.simplified {
        if c.no_beta {
            test.add_optional_input_edge::<T>();
        } else {
            test.add_input::<T>(&[h], &values(c.beta));
        }
    }
    test.add_attribute_float("epsilon", c.epsilon);
    if !c.bias.is_empty() {
        test.add_input::<T>(&[h], &values(c.bias));
    }
    test.add_output::<T>(&input_dims, &values(c.output));
    if !c.sum_output.is_empty() {
        // The second and third outputs are reserved for something else.
        test.add_optional_output_edge::<T>();
        test.add_optional_output_edge::<T>();
        test.add_output::<T>(&input_dims, &values(c.sum_output));
    }
    if let Some(abs_err) = c.abs_err {
        test.set_output_abs_err(abs_err);
    }
    test.run();
}

/// The original's `RunTest`, in float and in double.
fn run_test(c: &Case<'_>) {
    run_one::<f32>(c);
    run_one::<f64>(c);
}

const INPUT_1: [f64; 8] = [0.8, -0.5, 0.0, 1., 0.5, 0.2, 0.3, -0.6];
const SKIP_1: [f64; 8] = [0.1, -0.2, 0.3, 1.0, 0.5, 0.1, 0.4, 1.6];
const GAMMA: [f64; 4] = [0.3, 0.2, 4.0, 2.2];
const BETA: [f64; 4] = [0.2, 0.1, 0.4, 1.6];
const OUTPUT_1: [f64; 8] =
    [0.2843386, -0.17090578, -0.92897165, 4.692415, 0.46111652, -0.2133398, -0.29631004, 3.5148544];
const INPUT_2: [f64; 16] =
    [0.8, -0.5, 0.0, 1., 0.5, 0.2, 0.3, -0.6, 0.8, -0.5, 0.0, 1., 0.5, 0.2, 0.3, -0.6];
const SKIP_2: [f64; 16] =
    [0.1, -0.2, 0.3, 1.0, 0.5, 0.1, 0.4, 1.6, 1.8, -0.3, 0.0, 1., -0.5, 0.4, 0.8, -0.6];
const OUTPUT_2: [f64; 16] = [
    0.2843386,
    -0.17090578,
    -0.92897165,
    4.692415,
    0.46111652,
    -0.2133398,
    -0.29631004,
    3.5148544,
    0.5547043,
    -0.15080102,
    -2.3229825,
    3.2552867,
    0.1563148,
    0.21066919,
    4.943261,
    -1.7957965,
];
const INPUT_BIAS: [f64; 16] =
    [0.7, -0.4, -0.2, 1.2, 0.4, 0.3, 0.1, -0.4, 0.7, -0.4, -0.2, 1.2, 0.4, 0.3, 0.1, -0.4];
const BIAS: [f64; 4] = [0.1, -0.1, 0.2, -0.2];

fn base<'a>(batch_size: usize, sequence_length: usize) -> Case<'a> {
    Case { epsilon: EPSILON, batch_size, sequence_length, hidden_size: 4, ..Case::default() }
}

#[test]
fn skip_layer_norm_null_input() {
    run_test(&Case { gamma: &GAMMA, beta: &BETA, ..base(1, 0) });
}

#[test]
fn skip_layer_norm_batch1() {
    run_test(&Case {
        input: &INPUT_1,
        skip: &SKIP_1,
        gamma: &GAMMA,
        beta: &BETA,
        output: &OUTPUT_1,
        ..base(1, 2)
    });
}

#[test]
fn skip_layer_norm_batch1_no_beta() {
    let output = [
        0.08433859,
        -0.2709058,
        -1.3289716,
        3.0924153,
        0.26111653,
        -0.3133398,
        -0.69631004,
        1.9148544,
    ];
    run_test(&Case {
        input: &INPUT_1,
        skip: &SKIP_1,
        gamma: &GAMMA,
        output: &output,
        no_beta: true,
        ..base(1, 2)
    });
}

#[test]
fn skip_layer_norm_batch2() {
    run_test(&Case {
        input: &INPUT_2,
        skip: &SKIP_2,
        gamma: &GAMMA,
        beta: &BETA,
        output: &OUTPUT_2,
        ..base(2, 2)
    });
}

#[test]
fn skip_layer_norm_batch2_bias() {
    run_test(&Case {
        input: &INPUT_BIAS,
        skip: &SKIP_2,
        gamma: &GAMMA,
        beta: &BETA,
        bias: &BIAS,
        output: &OUTPUT_2,
        ..base(2, 2)
    });
}

#[test]
fn skip_layer_norm_batch2_bias_producing_optional_output() {
    // The original adds them in float.
    let sum: Vec<f64> = INPUT_BIAS
        .iter()
        .zip(&SKIP_2)
        .enumerate()
        .map(|(i, (&x, &s))| f64::from(x as f32 + s as f32 + BIAS[i % 4] as f32))
        .collect();
    run_test(&Case {
        input: &INPUT_BIAS,
        skip: &SKIP_2,
        gamma: &GAMMA,
        beta: &BETA,
        bias: &BIAS,
        output: &OUTPUT_2,
        sum_output: &sum,
        ..base(2, 2)
    });
}

#[test]
fn skip_layer_norm_batch2_token_count() {
    run_test(&Case {
        input: &INPUT_2,
        skip: &SKIP_2,
        gamma: &GAMMA,
        beta: &BETA,
        output: &OUTPUT_2,
        use_token_count: true,
        ..base(2, 2)
    });
}

#[test]
fn skip_simplified_layer_norm_batch1_float16() {
    let output = [0.3491, -0.1455, 0.0000, 3.2005, 0.3487, 0.0930, 2.7899, -3.0689];
    run_test(&Case {
        input: &INPUT_1,
        skip: &[0.0; 8],
        gamma: &GAMMA,
        output: &output,
        no_beta: true,
        simplified: true,
        abs_err: Some(0.01),
        ..base(1, 2)
    });
}

#[test]
fn skip_simplified_layer_norm_batch1_bias_float16() {
    run_test(&Case {
        input: &[
            0.12573242,
            -0.13208008,
            0.640625,
            0.10491943,
            -0.53564453,
            0.36157227,
            1.3037109,
            0.94726562,
        ],
        skip: &[
            -0.70361328,
            -1.265625,
            -0.62304688,
            0.0413208,
            -2.3242188,
            -0.21875,
            -1.2460938,
            -0.73242188,
        ],
        gamma: &[
            0.94580078, 0.96826172, 1.0410156, 1.1044922, 0.98730469, 1.1367188, 0.93359375,
            1.0351562,
        ],
        bias: &[
            0.45166016,
            0.04699707,
            -0.37182617,
            -0.4609375,
            -0.22888184,
            0.11010742,
            -0.50488281,
            -0.10461426,
        ],
        output: &[
            -0.09814453,
            -1.0732422,
            -0.30273438,
            -0.28515625,
            -2.5019531,
            0.23596191,
            -0.34277344,
            0.09362793,
        ],
        sum_output: &[
            -0.12646484,
            -1.3505859,
            -0.35424805,
            -0.31469727,
            -3.0878906,
            0.25292969,
            -0.44726562,
            0.11022949,
        ],
        epsilon: 1e-5,
        no_beta: true,
        simplified: true,
        abs_err: Some(0.01),
        hidden_size: 8,
        ..base(1, 1)
    });
}

#[test]
fn skip_layer_norm_batch2_skip_broadcast_no_batch_size() {
    let output: Vec<f64> = OUTPUT_1.iter().chain(&OUTPUT_1).copied().collect();
    run_test(&Case {
        input: &INPUT_2,
        skip: &SKIP_1,
        gamma: &GAMMA,
        beta: &BETA,
        output: &output,
        broadcast_skip: true,
        no_batch_size: true,
        ..base(2, 2)
    });
}

#[test]
fn skip_layer_norm_batch2_skip_broadcast_batch_size_1() {
    let output: Vec<f64> = OUTPUT_1.iter().chain(&OUTPUT_1).copied().collect();
    run_test(&Case {
        input: &INPUT_2,
        skip: &SKIP_1,
        gamma: &GAMMA,
        beta: &BETA,
        output: &output,
        broadcast_skip: true,
        ..base(2, 2)
    });
}

/// The original's `SkipLayerNormPrePack`: weights of the graph, all ones.
#[test]
fn skip_layer_norm_pre_pack() {
    let mut test = OpTester::with_domain(SKIP_LAYER_NORM, 1, ONNX_DOMAIN_CONTRIB);
    test.add_attribute_float("epsilon", 1e-5);
    test.add_input::<f32>(&[1, 2, 2], &[1.0; 4]);
    test.add_input::<f32>(&[1, 2, 2], &[1.0; 4]);
    test.add_input_initializer::<f32>(&[2], &[1.0; 2], true);
    test.add_input_initializer::<f32>(&[2], &[1.0; 2], true);
    test.add_output::<f32>(&[1, 2, 2], &[1.0; 4]);
    test.run();
}

/// A node whose weights are `skip`, `gamma`, `beta` and `bias` as given, and its expected failure.
fn rejects(op: &'static str, skip: &[usize], weights: &[(usize, bool)], expected: &str) {
    let mut test = OpTester::with_domain(op, 1, ONNX_DOMAIN_CONTRIB);
    test.add_attribute_float("epsilon", 1e-5);
    test.add_input::<f32>(&[1, 1, 2], &[1.0, 2.0]);
    let skip_len: usize = skip.iter().product();
    test.add_input_initializer::<f32>(skip, &vec![3.0; skip_len], true);
    for &(len, ones) in weights {
        let value = if ones { 1.0 } else { 0.0 };
        test.add_input_initializer::<f32>(&[len], &vec![value; len], true);
    }
    test.add_output::<f32>(&[1, 1, 2], &[0.0, 0.0]);
    test.run_expect_failure(expected);
}

#[test]
fn skip_layer_norm_pre_pack_rejects_short_gamma() {
    rejects(
        SKIP_LAYER_NORM,
        &[1, 1, 2],
        &[(1, true), (2, false)],
        "Last dimension of gamma and input does not match",
    );
}

#[test]
fn skip_layer_norm_pre_pack_rejects_short_skip() {
    rejects(
        SKIP_LAYER_NORM,
        &[1, 1, 1],
        &[(2, true), (2, false)],
        "last two dimensions of skip needs to be same as input",
    );
}

#[test]
fn skip_layer_norm_pre_pack_rejects_short_beta() {
    rejects(
        SKIP_LAYER_NORM,
        &[1, 1, 2],
        &[(2, true), (1, false)],
        "Last dimension of beta and input does not match",
    );
}

#[test]
fn skip_layer_norm_pre_pack_rejects_short_bias() {
    rejects(
        SKIP_LAYER_NORM,
        &[1, 1, 2],
        &[(2, true), (2, false), (1, false)],
        "Last dimension of bias and input does not match",
    );
}

#[test]
fn skip_simplified_layer_norm_pre_pack_rejects_short_bias() {
    rejects(
        SKIP_SIMPLIFIED_LAYER_NORM,
        &[1, 1, 2],
        &[(2, true), (1, false)],
        "Last dimension of bias and input does not match",
    );
}

#[test]
fn skip_layer_norm_pre_pack_rejects_mismatched_skip_shape() {
    let mut test = OpTester::with_domain(SKIP_LAYER_NORM, 1, ONNX_DOMAIN_CONTRIB);
    test.add_attribute_float("epsilon", 1e-5);
    test.add_input::<f32>(&[1, 5, 2], &[1.0; 10]);
    test.add_input_initializer::<f32>(&[1, 3, 2], &[1.0; 6], true);
    test.add_input_initializer::<f32>(&[2], &[1.0, 1.0], true);
    test.add_input_initializer::<f32>(&[2], &[0.0, 0.0], true);
    test.add_output::<f32>(&[1, 5, 2], &[0.0; 10]);
    test.run_expect_failure("last two dimensions of skip needs to be same as input");
}

#[test]
fn skip_layer_norm_pre_pack_allows_empty_skip() {
    let mut test = OpTester::with_domain(SKIP_LAYER_NORM, 1, ONNX_DOMAIN_CONTRIB);
    test.add_attribute_float("epsilon", 1e-5);
    test.add_input::<f32>(&[1, 0, 2], &[]);
    test.add_input_initializer::<f32>(&[1, 0, 2], &[], true);
    test.add_input_initializer::<f32>(&[2], &[1.0, 1.0], true);
    test.add_input_initializer::<f32>(&[2], &[0.0, 0.0], true);
    test.add_output::<f32>(&[1, 0, 2], &[]);
    test.run();
}
