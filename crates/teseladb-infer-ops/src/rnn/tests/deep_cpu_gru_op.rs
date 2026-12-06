// Origin: 5a7001b221e0d9c0c1bf6e2210c6faa95bb33f1078a2aabc54551675fd1fe9a0
//! The original's tests of `test/providers/cpu/rnn/deep_cpu_gru_op_test.cc`, translated (026 FR-117, FR-128): each
//! test keeps its name, opset, data and expected values; the names drop the original's prefix that names
//! it (D-170).
//! Out with their execution provider (they run only on another provider of the original):
//! ForwardDefaultActivationsSimpleWeightsNoBiasLayout1 (WebGPU only), GRU_ForwardDefaultActivations_LinearBeforeReset_OpSet22_CUDA.

use crate::rnn::helpers::calculate_buffer_element_count;
use crate::tests::support::{OpTester, dims};

// GRUTest.RuntimeScalarInputRejected (fix between 1.29.0 and 1.31.1, 026 T338)
#[test]
fn runtime_scalar_input_rejected() {
    let mut test = OpTester::with_opset("GRU", 14);
    test.add_shape_to_tensor_data(false);
    test.add_attribute_int("hidden_size", 1);
    test.add_input::<f32>(&[], &[1.0]);
    test.add_input::<f32>(&[1, 3, 1], &[1.0, 1.0, 1.0]);
    test.add_input::<f32>(&[1, 3, 1], &[1.0, 1.0, 1.0]);
    test.add_output::<f32>(&[1, 1, 1, 1], &[0.0]);
    test.add_optional_output_edge::<f32>();
    test.run_expect_failure("Input X must have 3 dimensions only");
}

// GRUTest.CalculateBufferElementCountThrowsOnOverflow
#[test]
fn calculate_buffer_element_count_throws_on_overflow() {
    assert!(calculate_buffer_element_count(&[i32::MAX, i32::MAX, 5]).is_err());
}

const DEFAULT_ACTIVATIONS: [&str; 2] = ["Sigmoid", "Tanh"];

/// The arguments of the original's `RunGruTest`, with its defaults in [`RunGruTest::defaults`].
struct RunGruTest<'a> {
    x_data: &'a [f32],
    w_data: &'a [f32],
    r_data: &'a [f32],
    y_data: &'a [f32],
    y_h_data: &'a [f32],
    input_size: i64,
    batch_size: i64,
    hidden_size: i64,
    seq_length: i64,
    b_data: Option<&'a [f32]>,
    initial_h_data: Option<&'a [f32]>,
    sequence_lengths: Option<&'a [i32]>,
    direction: &'a str,
    clip: f32,
    output_sequence: bool,
    linear_before_reset: bool,
    activations: Vec<&'a str>,
    activation_alphas: Vec<f32>,
    activation_betas: Vec<f32>,
}

impl RunGruTest<'_> {
    /// The original's defaults; the data and sizes, which it requires, empty.
    fn defaults() -> RunGruTest<'static> {
        RunGruTest {
            x_data: &[],
            w_data: &[],
            r_data: &[],
            y_data: &[],
            y_h_data: &[],
            input_size: 0,
            batch_size: 0,
            hidden_size: 0,
            seq_length: 0,
            b_data: None,
            initial_h_data: None,
            sequence_lengths: None,
            direction: "forward",
            clip: 9999.0,
            output_sequence: true,
            linear_before_reset: false,
            activations: DEFAULT_ACTIVATIONS.to_vec(),
            activation_alphas: Vec::new(),
            activation_betas: Vec::new(),
        }
    }

    /// The original's `RunGruTest` with layout 0, on the CPU.
    fn run(&self) {
        let mut test = OpTester::with_opset("GRU", 7);
        test.add_shape_to_tensor_data(true);
        let num_directions: i64 = if self.direction == "bidirectional" { 2 } else { 1 };
        let mut activations = self.activations.clone();
        if num_directions == 2 && activations.len() == 2 {
            // default to copying the activations so the same are used for forward and backwards
            activations.extend_from_within(..);
        }
        test.add_attribute_strings("activations", &activations);
        if !self.activation_alphas.is_empty() {
            test.add_attribute_floats("activation_alpha", &self.activation_alphas);
        }
        if !self.activation_betas.is_empty() {
            test.add_attribute_floats("activation_beta", &self.activation_betas);
        }
        test.add_attribute_string("direction", self.direction);
        test.add_attribute_int("hidden_size", self.hidden_size);
        test.add_attribute_int("linear_before_reset", i64::from(self.linear_before_reset));
        // if clip is a very big number (usually it is default value), don't set the clip
        if self.clip < 999.0 {
            test.add_attribute_float("clip", self.clip);
        }
        let (seq_length, batch_size, input_size, hidden_size) =
            (self.seq_length, self.batch_size, self.input_size, self.hidden_size);
        test.add_input::<f32>(&dims(&[seq_length, batch_size, input_size]), self.x_data);
        test.add_input_initializer::<f32>(
            &dims(&[num_directions, 3 * hidden_size, input_size]),
            self.w_data,
            true,
        );
        test.add_input_initializer::<f32>(
            &dims(&[num_directions, 3 * hidden_size, hidden_size]),
            self.r_data,
            true,
        );
        if let Some(b_data) = self.b_data {
            test.add_input_initializer::<f32>(
                &dims(&[num_directions, 6 * hidden_size]),
                b_data,
                true,
            );
        }
        if let Some(sequence_lengths) = self.sequence_lengths {
            test.add_input::<i32>(&dims(&[batch_size]), sequence_lengths);
        }
        if let Some(initial_h_data) = self.initial_h_data {
            test.add_input::<f32>(
                &dims(&[num_directions, batch_size, hidden_size]),
                initial_h_data,
            );
        }
        if self.output_sequence {
            test.add_output::<f32>(
                &dims(&[seq_length, num_directions, batch_size, hidden_size]),
                self.y_data,
            );
        } else {
            test.add_optional_output_edge::<f32>();
        }
        if !self.y_h_data.is_empty() {
            test.add_output::<f32>(
                &dims(&[num_directions, batch_size, hidden_size]),
                self.y_h_data,
            );
        } else {
            test.add_optional_output_edge::<f32>();
        }
        test.run();
    }
}

/// The original's `DefaultActivationsSimpleWeightsNoBias`.
fn default_activations_simple_weights_no_bias(
    direction: &str,
    y_data: &[f32],
    y_h_data: &[f32],
    linear_before_reset: bool,
) {
    let seq_length: i64 = 2;
    let batch_size: i64 = if linear_before_reset { 3 } else { 2 }; // extra row to validate usage of linear_output_
    let input_size: i64 = 1;
    let hidden_size: i64 = 3;

    let num_directions: i64 = if direction == "bidirectional" { 2 } else { 1 };

    let x_data: Vec<f32> = if linear_before_reset {
        vec![1.0, 2.0, 3.0, 10.0, 11.0, 12.0]
    } else {
        vec![1.0, 2.0, 10.0, 11.0]
    };

    let mut w_data: Vec<f32> = vec![
        0.1, 0.2, 0.3, // wz
        1.0, 2.0, 3.0, // wr
        10.0, 11.0, 12.0, // wh
    ];

    // duplicate for bidirectional
    if num_directions == 2 {
        w_data.extend_from_within(..);
    }

    let r_data: Vec<f32> = vec![0.1; (num_directions * 3 * hidden_size * hidden_size) as usize];

    let mut args = RunGruTest {
        x_data: &x_data,
        w_data: &w_data,
        r_data: &r_data,
        y_data,
        y_h_data,
        input_size,
        batch_size,
        hidden_size,
        seq_length,
        direction,
        linear_before_reset,
        ..RunGruTest::defaults()
    };
    args.run();

    // if Y_h_data is empty that tests Y_h not being returned. we need to have at least one output or
    // the node will get removed, so only test with output_sequence == false (no Y as output) if Y_h is not optional
    if !y_h_data.is_empty() {
        args.output_sequence = false;
        args.run();
    }
}

// GRUTest.ForwardDefaultActivationsSimpleWeightsNoBiasTwoRows
#[test]
fn forward_default_activations_simple_weights_no_bias_two_rows() {
    let y_data: Vec<f32> = vec![
        0.4750208, 0.450166, 0.4255575, 0.45016602, 0.40131235, 0.35434368, 0.6027093, 0.5083023,
        0.44950223, 0.5754369, 0.45485455, 0.3747841,
    ];

    let y_h_data: Vec<f32> =
        vec![0.6027093, 0.5083023, 0.44950223, 0.5754369, 0.45485455, 0.3747841];

    default_activations_simple_weights_no_bias("forward", &y_data, &y_h_data, false);

    // test Y_h not being returned
    default_activations_simple_weights_no_bias("forward", &y_data, &[], false);
}

// GRUTest.ReverseDefaultActivationsSimpleWeightsNoBiasTwoRows
#[test]
fn reverse_default_activations_simple_weights_no_bias_two_rows() {
    let y_data: Vec<f32> = vec![
        0.6082785, 0.50623393, 0.4426924, 0.5803454, 0.4527356, 0.36886263, 0.26894143, 0.11920292,
        0.04742587, 0.24973989, 0.09975048, 0.03557118,
    ];

    let y_h_data: Vec<f32> =
        vec![0.6082785, 0.50623393, 0.4426924, 0.5803454, 0.4527356, 0.36886263];

    default_activations_simple_weights_no_bias("reverse", &y_data, &y_h_data, false);
}

// GRUTest.BidirectionalDefaultActivationsSimpleWeightsNoBias
#[test]
fn bidirectional_default_activations_simple_weights_no_bias() {
    let y_data: Vec<f32> = vec![
        // forward output for input sequence 0
        0.4750208, 0.450166, 0.4255575, 0.45016602, 0.40131235, 0.35434368,
        // reverse output for input sequence 0 [sequence 1 in reversed input]
        0.6082785, 0.50623393, 0.4426924, 0.5803454, 0.4527356, 0.36886263,
        // forward output for input sequence 1
        0.6027093, 0.5083023, 0.44950223, 0.5754369, 0.45485455, 0.3747841,
        // reverse output for input sequence 1 [sequence 0 in reversed input]
        0.26894143, 0.11920292, 0.04742587, 0.24973989, 0.09975048, 0.03557118,
    ];

    let y_h_data: Vec<f32> = vec![
        // we did the forward processing of input[1] last
        0.6027093, 0.5083023, 0.44950223, 0.5754369, 0.45485455, 0.3747841,
        // and the reverse processing of input[0] last as the input order was reversed
        0.6082785, 0.50623393, 0.4426924, 0.5803454, 0.4527356, 0.36886263,
    ];

    default_activations_simple_weights_no_bias("bidirectional", &y_data, &y_h_data, false);
}

// GRUTest.BidirectionalDefaultActivationsSimpleWeightsNoBiasLinearBeforeReset
#[test]
fn bidirectional_default_activations_simple_weights_no_bias_linear_before_reset() {
    let y_data: Vec<f32> = vec![
        // forward output for input sequence 0
        0.4750208, 0.450166, 0.4255575, 0.45016602, 0.40131235, 0.35434368, 0.4255575, 0.35434369,
        0.2890505,
        // reverse output for input sequence 0 [sequence 1 in reversed input]
        0.6082785, 0.50623393, 0.4426924, 0.5803454, 0.4527356, 0.36886263, 0.5521325, 0.40092295,
        0.30118297, // forward output for input sequence 1
        0.6027093, 0.5083023, 0.44950223, 0.5754369, 0.45485455, 0.3747841, 0.54791767, 0.40301081,
        0.30608854,
        // reverse output for input sequence 1 [sequence 0 in reversed input]
        0.26894143, 0.11920292, 0.04742587, 0.24973989, 0.09975048, 0.03557118, 0.2314752,
        0.08317269, 0.02659699,
    ];

    let y_h_data: Vec<f32> = vec![
        // we did the forward processing of input[1] last
        0.6027093, 0.5083023, 0.44950223, 0.5754369, 0.45485455, 0.3747841, 0.54791767, 0.40301081,
        0.30608854,
        // and the reverse processing of input[0] last as the input order was reversed
        0.6082785, 0.50623393, 0.4426924, 0.5803454, 0.4527356, 0.36886263, 0.5521325, 0.40092295,
        0.30118297,
    ];

    default_activations_simple_weights_no_bias("bidirectional", &y_data, &y_h_data, true);
}

/// The original's `DefaultActivationsSimpleWeightsWithBias`.
fn default_activations_simple_weights_with_bias(
    direction: &str,
    y_data: &[f32],
    linear_before_reset: bool,
    one_row: bool,
) {
    let seq_length: i64 = 2;
    let batch_size: i64 = if one_row { 1 } else { 2 }; // if 2 take batch_parallel_ path. if 1, don't.
    let input_size: i64 = 1;
    let hidden_size: i64 = 3;

    let num_directions: i64 = if direction == "bidirectional" { 2 } else { 1 };

    let x_data: Vec<f32> =
        if batch_size == 2 { vec![-0.1, 0.2, -0.3, 0.4] } else { vec![-0.1, -0.3] };

    let mut w_data: Vec<f32> = vec![
        0.1, 0.2, 0.3, // wz
        0.2, 0.3, 0.1, // wr
        0.3, 0.1, 0.2, // wh
    ];

    let mut b_data: Vec<f32> = vec![
        -0.01, 0.1, 0.01, // Wb[zrh]
        -0.2, -0.02, 0.02, //
        0.3, -0.3, -0.3, //
        -0.03, 0.5, -0.7, // Rb[zrh]
        0.05, -0.7, 0.3, //
        0.07, -0.03, 0.5,
    ];

    // duplicate for bidirectional
    if num_directions == 2 {
        w_data.extend_from_within(..);
        b_data.extend_from_within(..);
    }

    let r_data: Vec<f32> = vec![0.1; (num_directions * 3 * hidden_size * hidden_size) as usize];

    RunGruTest {
        x_data: &x_data,
        w_data: &w_data,
        r_data: &r_data,
        y_data,
        y_h_data: &[],
        input_size,
        batch_size,
        hidden_size,
        seq_length,
        b_data: Some(&b_data),
        direction,
        clip: 999.0,
        output_sequence: true,
        linear_before_reset,
        ..RunGruTest::defaults()
    }
    .run();
}

// GRUTest.ForwardDefaultActivationsSimpleWeightsWithBiasBatchParallel
#[test]
fn forward_default_activations_simple_weights_with_bias_batch_parallel() {
    let y_data: Vec<f32> = vec![
        0.16783132,
        -0.11754231,
        0.11977843,
        0.2046872,
        -0.10372487,
        0.1536585,
        0.22688604,
        -0.19698407,
        0.14017843,
        0.33386092,
        -0.15799662,
        0.2381169,
    ];

    default_activations_simple_weights_with_bias("forward", &y_data, false, false);
}

// GRUTest.ForwardDefaultActivationsSimpleWeightsWithBiasBatchParallelLinearBeforeReset
#[test]
fn forward_default_activations_simple_weights_with_bias_batch_parallel_linear_before_reset() {
    let y_data: Vec<f32> = vec![
        0.15024948,
        -0.11097029,
        -0.02121867,
        0.18887489,
        -0.09747667,
        0.02093463,
        0.19538902,
        -0.19016478,
        -0.05644283,
        0.3085685,
        -0.15190377,
        0.05999807,
    ];

    let linear_before_reset: bool = true;
    default_activations_simple_weights_with_bias("forward", &y_data, linear_before_reset, false);
}

// GRUTest.ReverseDefaultActivationsSimpleWeightsWithBiasBatchParallelLinearBeforeReset
#[test]
fn reverse_default_activations_simple_weights_with_bias_batch_parallel_linear_before_reset() {
    let y_data: Vec<f32> = vec![
        0.209107,
        -0.18880953,
        -0.04005555,
        0.29700265,
        -0.1530812,
        0.04537245,
        0.12252139,
        -0.12032216,
        -0.05064924,
        0.21249877,
        -0.08884402,
        0.04751285,
    ];

    let linear_before_reset: bool = true;
    default_activations_simple_weights_with_bias("reverse", &y_data, linear_before_reset, false);
}

// test forward !batch_parallel_ path with linear_before_reset
// GRUTest.ForwardDefaultActivationsSimpleWeightsWithBiasLinearBeforeReset
#[test]
fn forward_default_activations_simple_weights_with_bias_linear_before_reset() {
    let y_data: Vec<f32> =
        vec![0.15024948, -0.11097029, -0.02121867, 0.19538902, -0.19016478, -0.05644283];

    let linear_before_reset: bool = true;
    let one_row: bool = true;
    default_activations_simple_weights_with_bias("forward", &y_data, linear_before_reset, one_row);
}

// test reverse !batch_parallel_ path with linear_before_reset
// GRUTest.ReverseDefaultActivationsSimpleWeightsWithBiasLinearBeforeReset
#[test]
fn reverse_default_activations_simple_weights_with_bias_linear_before_reset() {
    let y_data: Vec<f32> =
        vec![0.209107, -0.18880953, -0.04005555, 0.12252139, -0.12032216, -0.05064924];

    let linear_before_reset: bool = true;
    let one_row: bool = true;
    default_activations_simple_weights_with_bias("reverse", &y_data, linear_before_reset, one_row);
}

// Legacy tests from LotusRT

/// The original's `DeepCpuGruOpTestContext`: the weights of a GRU of hidden size 2 (32 with `large_hidden`) in one
/// or both directions, run by [`DeepCpuGruOpTestContext::run_test`] with and without the output sequence.
struct DeepCpuGruOpTestContext {
    input_size: i64,
    hidden_dim: i64,
    use_bias: bool,
    direction: &'static str,
    activation_func_names: Vec<&'static str>,
    alphas: Vec<f32>,
    betas: Vec<f32>,
    gru_input_weights: Vec<f32>,
    gru_recurrent_weights: Vec<f32>,
    gru_bias: Vec<f32>,
    /// The original's last argument of `RunTest`, false unless a test sets it.
    linear_before_reset: bool,
}

impl DeepCpuGruOpTestContext {
    /// The original's constructor with its defaults: bias, no alphas or betas, hidden size 2, input size 2.
    fn new(direction: &'static str, activations: &[&'static str]) -> DeepCpuGruOpTestContext {
        DeepCpuGruOpTestContext::with(direction, activations, true, &[], &[], false, 2)
    }

    /// The original's constructor.
    fn with(
        direction: &'static str,
        activations: &[&'static str],
        use_bias: bool,
        alpha: &[f32],
        beta: &[f32],
        large_hidden: bool,
        input_size: i64,
    ) -> DeepCpuGruOpTestContext {
        let hidden_dim: i64 = if large_hidden { 32 } else { 2 };
        let num_directions = if direction == "bidirectional" { 2 } else { 1 };
        let (gru_input_weights, gru_recurrent_weights, gru_bias) = if large_hidden {
            let input_weight_block_size = (input_size * hidden_dim) as usize;
            let hidden_weight_block_size = (hidden_dim * hidden_dim) as usize;
            let hidden = hidden_dim as usize;
            let mut gru_input_weights = vec![0.0f32; 3 * input_weight_block_size];
            let mut gru_hidden_weights = vec![0.0f32; 3 * hidden_weight_block_size];
            let mut gru_bias = vec![0.0f32; 6 * hidden];

            // Construction of input weights.
            for i in 0..input_weight_block_size {
                gru_input_weights[i] = 0.1;
                gru_input_weights[i + input_weight_block_size] = 0.2;
                gru_input_weights[i + 2 * input_weight_block_size] = 0.3;
            }

            for i in 0..hidden {
                let diag_index = i * hidden + i;
                gru_hidden_weights[diag_index] = 0.1 + 0.1 * (i % 2) as f32;
                gru_hidden_weights[diag_index + hidden_weight_block_size] =
                    0.1 + 0.1 * (i % 3) as f32;
                gru_hidden_weights[diag_index + 2 * hidden_weight_block_size] =
                    0.1 + 0.1 * (i % 5) as f32;
            }

            for i in 0..hidden {
                gru_bias[i] = 0.1;
                gru_bias[i + hidden] = 0.2;
                gru_bias[i + 2 * hidden] = 0.3;
            }
            // The recurrence biases (the second half) stay 0.

            (
                gru_input_weights.repeat(num_directions),
                gru_hidden_weights.repeat(num_directions),
                gru_bias.repeat(num_directions),
            )
        } else {
            let input_weights: Vec<f32> = vec![
                -0.494659, 0.0453352, -0.487793, 0.417264, // Wz
                -0.0091708, -0.255364, -0.106952, -0.266717, // Wr
                -0.0888852, -0.428709, -0.283349, 0.208792, // Wh
            ];
            let recurrent_weights: Vec<f32> = vec![
                0.146626, -0.0620289, -0.0815302, 0.100482, // Rz
                -0.228172, 0.405972, 0.31576, 0.281487, // Rr
                -0.394864, 0.42111, -0.386624, -0.390225, // Rh
            ];
            let bias: Vec<f32> = vec![
                0.381619, 0.0323954, // Wbz
                -0.258721, 0.45056, // Wbr
                -0.250755, 0.0967895, // Wbh
                0.0, 0.0, // Rbz
                -0.0, 0.0, // Rbr
                -0.0, 0.0, // Rbh
            ];
            // kBidirectional weights repeat the unidirectional ones for the reverse direction.
            (
                input_weights.repeat(num_directions),
                recurrent_weights.repeat(num_directions),
                bias.repeat(num_directions),
            )
        };
        DeepCpuGruOpTestContext {
            input_size,
            hidden_dim,
            use_bias,
            direction,
            activation_func_names: activations.to_vec(),
            alphas: alpha.to_vec(),
            betas: beta.to_vec(),
            gru_input_weights,
            gru_recurrent_weights,
            gru_bias,
            linear_before_reset: false,
        }
    }

    /// The original's `RunTest`: runs with and without output_sequence. `expected` holds `Y` and `Y_h`.
    fn run_test(
        &self,
        x: &[f32],
        batch_size: i64,
        seq_length: i64,
        sequence_lens: &[i32],
        initial_h: Option<&[f32]>,
        expected: (&[f32], &[f32]),
    ) {
        for output_sequence in [true, false] {
            RunGruTest {
                x_data: x,
                w_data: &self.gru_input_weights,
                r_data: &self.gru_recurrent_weights,
                y_data: expected.0,
                y_h_data: expected.1,
                input_size: self.input_size,
                batch_size,
                hidden_size: self.hidden_dim,
                seq_length,
                b_data: if self.use_bias { Some(&self.gru_bias) } else { None },
                initial_h_data: initial_h,
                sequence_lengths: Some(sequence_lens),
                direction: self.direction,
                // The original's 9999999999.f, the same float.
                clip: 10_000_000_000.0,
                output_sequence,
                linear_before_reset: self.linear_before_reset,
                activations: self.activation_func_names.clone(),
                activation_alphas: self.alphas.clone(),
                activation_betas: self.betas.clone(),
            }
            .run();
        }
    }
}
// GRUTest.TestGRUOpForwardBasic
#[test]
fn test_gru_op_forward_basic() {
    let direction = "forward";
    let activations: Vec<&str> = vec!["Sigmoid", "Tanh"];

    let ctx = DeepCpuGruOpTestContext::new(direction, &activations);

    let batch: i64 = 1;
    let seq_length: i64 = 2;
    let x: Vec<f32> = vec![-0.455351, -0.276391, -0.185934, -0.269585];
    let sequence_length: Vec<i32> = vec![2];
    let initial_h: Vec<f32> = vec![0.0, 0.0];
    let expected_y: Vec<f32> = vec![-0.03255286, 0.0774838, -0.05556786, 0.0785508];
    let expected_y_h: Vec<f32> = vec![-0.05556786, 0.0785508];

    ctx.run_test(
        &x,
        batch,
        seq_length,
        &sequence_length,
        Some(&initial_h),
        (&expected_y, &expected_y_h),
    );
}

// GRUTest.TestGRUOpBackwardBasic
#[test]
fn test_gru_op_backward_basic() {
    let direction = "reverse";
    let activations: Vec<&str> = vec!["Sigmoid", "Tanh"];

    let ctx = DeepCpuGruOpTestContext::new(direction, &activations);

    let batch_size: i64 = 1;
    let seq_length: i64 = 2;
    let x: Vec<f32> = vec![-0.185934, -0.269585, -0.455351, -0.276391];
    let sequence_length: Vec<i32> = vec![2];
    let initial_h: Vec<f32> = vec![0.0, 0.0];
    let expected_y: Vec<f32> = vec![-0.05556786, 0.0785508, -0.03255286, 0.0774838];
    let expected_y_h: Vec<f32> = vec![-0.05556786, 0.0785508];

    ctx.run_test(
        &x,
        batch_size,
        seq_length,
        &sequence_length,
        Some(&initial_h),
        (&expected_y, &expected_y_h),
    );
}

// GRUTest.TestGRUOpBidirectionalBasic
#[test]
fn test_gru_op_bidirectional_basic() {
    let direction = "bidirectional";
    let activations: Vec<&str> = vec!["Sigmoid", "Tanh", "Sigmoid", "Tanh"];

    let ctx = DeepCpuGruOpTestContext::new(direction, &activations);

    let batch_size: i64 = 1;
    let seq_length: i64 = 2;
    let x: Vec<f32> = vec![-0.455351, -0.276391, -0.185934, -0.269585];
    let sequence_length: Vec<i32> = vec![2];
    let initial_h: Vec<f32> = vec![0.0, 0.0, 0.0, 0.0];
    let expected_y: Vec<f32> = vec![
        -0.03255286,
        0.0774838,
        -0.05469977,
        0.1004222,
        -0.05556786,
        0.0785508,
        -0.04566499,
        0.04621252,
    ];
    let expected_y_h: Vec<f32> = vec![-0.05556786, 0.0785508, -0.05469977, 0.1004222];

    ctx.run_test(
        &x,
        batch_size,
        seq_length,
        &sequence_length,
        Some(&initial_h),
        (&expected_y, &expected_y_h),
    );
}

// GRUTest.TestGRUOpForwardActivation
#[test]
fn test_gru_op_forward_activation() {
    let direction = "forward";
    let activations: Vec<&str> = vec!["Tanh", "Sigmoid"];

    let ctx = DeepCpuGruOpTestContext::new(direction, &activations);

    let batch_size: i64 = 1;
    let seq_length: i64 = 2;
    let x: Vec<f32> = vec![-0.455351, -0.276391, -0.185934, -0.269585];
    let sequence_length: Vec<i32> = vec![2];
    let initial_h: Vec<f32> = vec![0.0, 0.0];
    let expected_y: Vec<f32> = vec![0.222789, 0.4669829, 0.3810334, 0.4944591];
    let expected_y_h: Vec<f32> = vec![0.3810334, 0.4944591];

    ctx.run_test(
        &x,
        batch_size,
        seq_length,
        &sequence_length,
        Some(&initial_h),
        (&expected_y, &expected_y_h),
    );
}

// GRUTest.TestGRUOpForwardInitialHiddenState
#[test]
fn test_gru_op_forward_initial_hidden_state() {
    let direction = "forward";
    let activations: Vec<&str> = vec!["Sigmoid", "Tanh"];

    let ctx = DeepCpuGruOpTestContext::new(direction, &activations);

    let batch_size: i64 = 1;
    let seq_length: i64 = 2;
    let x: Vec<f32> = vec![-0.455351, -0.276391, -0.185934, -0.269585];
    let sequence_length: Vec<i32> = vec![2];
    let initial_h: Vec<f32> = vec![0.5, -0.5];
    let expected_y: Vec<f32> = vec![0.2366661, -0.1500429, 0.07378622, -0.02782359];
    let expected_y_h: Vec<f32> = vec![0.07378622, -0.02782359];

    ctx.run_test(
        &x,
        batch_size,
        seq_length,
        &sequence_length,
        Some(&initial_h),
        (&expected_y, &expected_y_h),
    );
}

// GRUTest.TestGRUOpForwardBatch
#[test]
fn test_gru_op_forward_batch() {
    let direction = "forward";
    let activations: Vec<&str> = vec!["Sigmoid", "Tanh"];

    let ctx = DeepCpuGruOpTestContext::new(direction, &activations);

    let batch_size: i64 = 2;
    let seq_length: i64 = 2;
    let x: Vec<f32> = vec![
        -0.455351, -0.276391, -0.455351, -0.276391, -0.185934, -0.269585, -0.185934, -0.269585,
    ];
    let sequence_length: Vec<i32> = vec![2, 2];
    let initial_h: Vec<f32> = vec![0.5, -0.5, 0.0, 0.0];
    let expected_y: Vec<f32> = vec![
        0.2366661,
        -0.1500429,
        -0.03255286,
        0.0774838,
        0.07378622,
        -0.02782359,
        -0.05556786,
        0.0785508,
    ];

    let expected_y_h: Vec<f32> = vec![0.07378622, -0.02782359, -0.05556786, 0.0785508];

    ctx.run_test(
        &x,
        batch_size,
        seq_length,
        &sequence_length,
        Some(&initial_h),
        (&expected_y, &expected_y_h),
    );
}

// GRUTest.TestGRUOpForwardBatchLinearBeforeReset
#[test]
fn test_gru_op_forward_batch_linear_before_reset() {
    let direction = "forward";
    let activations: Vec<&str> = vec!["Sigmoid", "Tanh"];

    let mut ctx = DeepCpuGruOpTestContext::new(direction, &activations);

    let batch_size: i64 = 2;
    let seq_length: i64 = 2;
    let x: Vec<f32> = vec![
        -0.455351, -0.276391, -0.455351, -0.276391, -0.185934, -0.269585, -0.185934, -0.269585,
    ];
    let sequence_length: Vec<i32> = vec![2, 2];
    let initial_h: Vec<f32> = vec![0.5, -0.5, 0.0, 0.0];
    let expected_y: Vec<f32> = vec![
        0.2539424,
        -0.17420778,
        -0.03255286,
        0.07748379,
        0.08749971,
        -0.0485242,
        -0.057734784,
        0.079616584,
    ];

    let expected_y_h: Vec<f32> = vec![0.08749971, -0.0485242, -0.057734784, 0.079616584];

    ctx.linear_before_reset = true;
    ctx.run_test(
        &x,
        batch_size,
        seq_length,
        &sequence_length,
        Some(&initial_h),
        (&expected_y, &expected_y_h),
    );
}

// GRUTest.TestGRUOpGrowBatchSequenceLength
#[test]
fn test_gru_op_grow_batch_sequence_length() {
    let direction = "forward";
    let activations: Vec<&str> = vec!["Sigmoid", "Tanh"];

    let ctx = DeepCpuGruOpTestContext::new(direction, &activations);

    let batch_size: i64 = 1;
    let seq_length: i64 = 2;
    let x: Vec<f32> = vec![-0.455351, -0.276391, -0.185934, -0.269585];
    let sequence_length: Vec<i32> = vec![2];
    let initial_h: Vec<f32> = vec![0.0, 0.0];
    let expected_y: Vec<f32> = vec![-0.03255286, 0.0774838, -0.05556786, 0.0785508];
    let expected_y_h: Vec<f32> = vec![-0.05556786, 0.0785508];

    ctx.run_test(
        &x,
        batch_size,
        seq_length,
        &sequence_length,
        Some(&initial_h),
        (&expected_y, &expected_y_h),
    );

    let batch2: i64 = 2;
    let seq_length2: i64 = 2;
    let x2: Vec<f32> =
        vec![-0.455351, -0.276391, -0.455351, -0.276391, -0.185934, -0.269585, 0.0, 0.0];
    let sequence_length2: Vec<i32> = vec![2, 1];
    let initial_h2: Vec<f32> = vec![0.5, -0.5, 0.0, 0.0];
    let expected_y2: Vec<f32> =
        vec![0.2366661, -0.1500429, -0.03255286, 0.0774838, 0.07378622, -0.02782359, 0.0, 0.0];

    let expected_y_h2: Vec<f32> = vec![0.07378622, -0.02782359, -0.03255286, 0.0774838];

    ctx.run_test(
        &x2,
        batch2,
        seq_length2,
        &sequence_length2,
        Some(&initial_h2),
        (&expected_y2, &expected_y_h2),
    );
}

// GRUTest.TestGRUOpGrowBatchSequenceLengthLinearBeforeReset
#[test]
fn test_gru_op_grow_batch_sequence_length_linear_before_reset() {
    let direction = "forward";
    let activations: Vec<&str> = vec!["Sigmoid", "Tanh"];

    let mut ctx = DeepCpuGruOpTestContext::new(direction, &activations);

    let batch_size: i64 = 1;
    let seq_length: i64 = 2;
    let x: Vec<f32> = vec![-0.455351, -0.276391, -0.185934, -0.269585];
    let sequence_length: Vec<i32> = vec![2];
    let initial_h: Vec<f32> = vec![0.0, 0.0];
    let expected_y: Vec<f32> = vec![-0.03255286, 0.07748379, -0.057734784, 0.079616584];
    let expected_y_h: Vec<f32> = vec![-0.057734784, 0.079616584];

    ctx.linear_before_reset = true;
    ctx.run_test(
        &x,
        batch_size,
        seq_length,
        &sequence_length,
        Some(&initial_h),
        (&expected_y, &expected_y_h),
    );

    let batch2: i64 = 2;
    let seq_length2: i64 = 2;
    let x2: Vec<f32> =
        vec![-0.455351, -0.276391, -0.455351, -0.276391, -0.185934, -0.269585, 0.0, 0.0];
    let sequence_length2: Vec<i32> = vec![2, 1];
    let initial_h2: Vec<f32> = vec![0.5, -0.5, 0.0, 0.0];
    let expected_y2: Vec<f32> =
        vec![0.2539424, -0.17420778, -0.03255286, 0.07748379, 0.08749971, -0.0485242, 0.0, 0.0];

    let expected_y_h2: Vec<f32> = vec![0.08749971, -0.0485242, -0.03255286, 0.07748379];

    ctx.run_test(
        &x2,
        batch2,
        seq_length2,
        &sequence_length2,
        Some(&initial_h2),
        (&expected_y2, &expected_y_h2),
    );
}

// GRUTest.TestGRUOpSequenceLengthWithBidirectionalLinearBeforeResetB1
#[test]
fn test_gru_op_sequence_length_with_bidirectional_linear_before_reset_b1() {
    let direction = "bidirectional";
    let activations: Vec<&str> = vec!["Sigmoid", "Tanh", "Sigmoid", "Tanh"];

    let mut ctx = DeepCpuGruOpTestContext::new(direction, &activations);

    let batch_size: i64 = 1;
    let seq_length: i64 = 2;
    let x: Vec<f32> = vec![-0.455351, -0.276391, -0.185934, -0.269585];
    let sequence_length: Vec<i32> = vec![2];
    let initial_h: Vec<f32> = vec![0.0, 0.0, 0.0, 0.0];
    let expected_y: Vec<f32> = vec![
        -0.03255286,
        0.07748379,
        -0.055931002,
        0.101836264,
        -0.057734784,
        0.079616584,
        -0.045664992,
        0.046212524,
    ];

    let expected_y_h: Vec<f32> = vec![-0.057734784, 0.079616584, -0.055931002, 0.101836264];

    ctx.linear_before_reset = true;
    ctx.run_test(
        &x,
        batch_size,
        seq_length,
        &sequence_length,
        Some(&initial_h),
        (&expected_y, &expected_y_h),
    );
}

// GRUTest.TestGRUOpSequenceLengthWithBidirectionalLinearBeforeResetB2
#[test]
fn test_gru_op_sequence_length_with_bidirectional_linear_before_reset_b2() {
    let direction = "bidirectional";
    let activations: Vec<&str> = vec!["Sigmoid", "Tanh", "Sigmoid", "Tanh"];

    let mut ctx = DeepCpuGruOpTestContext::new(direction, &activations);

    let batch_size: i64 = 1;
    let seq_length: i64 = 2;
    let x: Vec<f32> = vec![0.855351, 0.676391, 0.585934, 0.669585];
    let sequence_length: Vec<i32> = vec![2];
    let initial_h: Vec<f32> = vec![0.0, 0.0, 0.0, 0.0];
    let expected_y: Vec<f32> = vec![
        -0.27591857,
        -0.002285585,
        -0.38557857,
        0.0370728,
        -0.3821348,
        0.060764153,
        -0.24875176,
        0.034768913,
    ];
    let expected_y_h: Vec<f32> = vec![-0.3821348, 0.060764153, -0.38557857, 0.0370728];

    ctx.linear_before_reset = true;
    ctx.run_test(
        &x,
        batch_size,
        seq_length,
        &sequence_length,
        Some(&initial_h),
        (&expected_y, &expected_y_h),
    );
}

// GRUTest.TestGRUOpSequenceLengthWithBidirectionalLinearBeforeReset
#[test]
fn test_gru_op_sequence_length_with_bidirectional_linear_before_reset() {
    let direction = "bidirectional";
    let activations: Vec<&str> = vec!["Sigmoid", "Tanh", "Sigmoid", "Tanh"];

    let mut ctx = DeepCpuGruOpTestContext::new(direction, &activations);

    let batch_size: i64 = 2;
    let seq_length: i64 = 2;
    let x: Vec<f32> =
        vec![-0.455351, -0.276391, 0.855351, 0.676391, -0.185934, -0.269585, 0.585934, 0.669585];
    let sequence_length: Vec<i32> = vec![2, 1];
    let initial_h: Vec<f32> = vec![0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
    let expected_y: Vec<f32> = vec![
        -0.03255286,
        0.07748379,
        -0.27591857,
        -0.002285585,
        -0.055931002,
        0.101836264,
        -0.27591857,
        -0.002285585,
        -0.057734784,
        0.079616584,
        0.0,
        0.0,
        -0.045664992,
        0.046212524,
        0.0,
        0.0,
    ];
    let expected_y_h: Vec<f32> = vec![
        -0.057734784,
        0.079616584,
        -0.27591857,
        -0.002285585,
        -0.055931002,
        0.101836264,
        -0.27591857,
        -0.002285585,
    ];

    ctx.linear_before_reset = true;
    ctx.run_test(
        &x,
        batch_size,
        seq_length,
        &sequence_length,
        Some(&initial_h),
        (&expected_y, &expected_y_h),
    );
}

// GRUTest.TestGRUOpShorterSeqInMiddle
#[test]
fn test_gru_op_shorter_seq_in_middle() {
    let direction = "bidirectional";
    let activations: Vec<&str> = vec!["Sigmoid", "Tanh", "Sigmoid", "Tanh"];

    let mut ctx = DeepCpuGruOpTestContext::new(direction, &activations);

    let batch_size: i64 = 3;
    let seq_length: i64 = 2;
    let x: Vec<f32> = vec![
        -0.455351, -0.276391, 0.855351, 0.676391, -0.185934, -0.269585, -0.585934, 0.669585,
        -0.351455, -0.391276, 0.670351, 0.894676,
    ];
    let sequence_length: Vec<i32> = vec![2, 1, 2];
    let initial_h: Vec<f32> = vec![0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
    let expected_y: Vec<f32> = vec![
        -0.03255286,
        0.07748379,
        -0.27591857,
        -0.002285585,
        -0.045664992,
        0.046212524,
        -0.10845291,
        0.15118939,
        -0.27591857,
        -0.002285585,
        -0.19500656,
        0.096104026,
        -0.16712743,
        0.1817691,
        0.0,
        0.0,
        -0.30736172,
        0.068671584,
        -0.14940709,
        0.13563487,
        0.0,
        0.0,
        -0.28665,
        0.04485066,
    ];
    let expected_y_h: Vec<f32> = vec![
        -0.16712743,
        0.1817691,
        -0.27591857,
        -0.002285585,
        -0.30736172,
        0.068671584,
        -0.10845291,
        0.15118939,
        -0.27591857,
        -0.002285585,
        -0.19500656,
        0.096104026,
    ];

    ctx.linear_before_reset = true;
    ctx.run_test(
        &x,
        batch_size,
        seq_length,
        &sequence_length,
        Some(&initial_h),
        (&expected_y, &expected_y_h),
    );
}

// GRUTest.TestGRUOpZeroSeqInMiddle
#[test]
fn test_gru_op_zero_seq_in_middle() {
    let direction = "bidirectional";
    let activations: Vec<&str> = vec!["Sigmoid", "Tanh", "Sigmoid", "Tanh"];

    let mut ctx = DeepCpuGruOpTestContext::new(direction, &activations);

    let batch_size: i64 = 4;
    let seq_length: i64 = 2;
    let x: Vec<f32> = vec![
        -0.455351, -0.276391, 0.855351, 0.676391, -0.185934, -0.269585, -0.585934, 0.669585,
        -0.351455, -0.391276, 0.670351, 0.894676, 0.987653, 1.876567, -1.234357, -0.775668,
    ];
    let sequence_length: Vec<i32> = vec![2, 0, 2, 2];
    let initial_h: Vec<f32> =
        vec![0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];

    let expected_y: Vec<f32> = vec![
        -0.03255286,
        0.07748379,
        0.0,
        0.0,
        -0.045664992,
        0.046212524,
        -0.14940709,
        0.13563487,
        -0.039867647,
        0.1030099,
        0.0,
        0.0,
        -0.2552364,
        0.12586246,
        -0.111192785,
        0.1987709,
        -0.03173454,
        0.08986821,
        0.0,
        0.0,
        -0.434484,
        0.11241096,
        -0.03739091,
        0.1958667,
        -0.01907222,
        0.05593145,
        0.0,
        0.0,
        -0.41217405,
        0.08587909,
        0.05249478,
        0.11720803,
    ];

    let expected_y_h: Vec<f32> = vec![
        -0.03173454,
        0.08986821,
        0.0,
        0.0,
        -0.434484,
        0.11241096,
        -0.03739091,
        0.1958667,
        -0.039867647,
        0.1030099,
        0.0,
        0.0,
        -0.2552364,
        0.12586246,
        -0.111192785,
        0.1987709,
    ];

    ctx.linear_before_reset = true;
    ctx.run_test(
        &x,
        batch_size,
        seq_length,
        &sequence_length,
        Some(&initial_h),
        (&expected_y, &expected_y_h),
    );
}

// GRUTest.TestGRUOpSequenceLengthWithPartialZero
#[test]
fn test_gru_op_sequence_length_with_partial_zero() {
    let direction = "bidirectional";
    let activations: Vec<&str> = vec!["Sigmoid", "Tanh", "Sigmoid", "Tanh"];

    let ctx = DeepCpuGruOpTestContext::new(direction, &activations);

    let batch_size: i64 = 2;
    let seq_length: i64 = 2;
    let x: Vec<f32> =
        vec![-0.455351, -0.276391, 0.455351, 0.276391, -0.185934, -0.269585, 0.185934, 0.269585];
    let sequence_length: Vec<i32> = vec![2, 0];
    let initial_h: Vec<f32> = vec![0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
    let expected_y: Vec<f32> = vec![
        -0.03255286,
        0.0774838,
        0.0,
        0.0,
        -0.05469977,
        0.1004222,
        0.0,
        0.0,
        -0.05556786,
        0.0785508,
        0.0,
        0.0,
        -0.04566499,
        0.04621252,
        0.0,
        0.0,
    ];
    let expected_y_h: Vec<f32> =
        vec![-0.05556786, 0.0785508, 0.0, 0.0, -0.05469977, 0.1004222, 0.0, 0.0];

    ctx.run_test(
        &x,
        batch_size,
        seq_length,
        &sequence_length,
        Some(&initial_h),
        (&expected_y, &expected_y_h),
    );
}

// GRUTest.TestGRUOpSequenceLengthShorterThanInputSequenceLength
#[test]
fn test_gru_op_sequence_length_shorter_than_input_sequence_length() {
    let direction = "bidirectional";
    let activations: Vec<&str> = vec!["Sigmoid", "Tanh", "Sigmoid", "Tanh"];

    let ctx = DeepCpuGruOpTestContext::new(direction, &activations);

    let batch: i64 = 1;
    let seq_length: i64 = 2;

    let x: Vec<f32> = vec![-0.455351, -0.276391, -0.185934, -0.269585];

    let sequence_lengths: Vec<i32> = vec![1];

    let initial_h: Vec<f32> = vec![0.0, 0.0, -0.04566499, 0.04621252];

    let expected_y: Vec<f32> =
        vec![-0.03255286, 0.0774838, -0.05469977, 0.1004222, 0.0, 0.0, 0.0, 0.0];

    let expected_y_h: Vec<f32> = vec![-0.03255286, 0.0774838, -0.05469977, 0.1004222];

    ctx.run_test(
        &x,
        batch,
        seq_length,
        &sequence_lengths,
        Some(&initial_h),
        (&expected_y, &expected_y_h),
    );
}

// GRUTest.TestGRUOpSequenceLengthAllZeros
#[test]
fn test_gru_op_sequence_length_all_zeros() {
    let direction = "forward";
    let activations: Vec<&str> = vec!["Sigmoid", "Tanh"];

    let ctx = DeepCpuGruOpTestContext::new(direction, &activations);

    let batch: i64 = 2;
    let seq_length: i64 = 2;
    let x: Vec<f32> =
        vec![-0.455351, -0.276391, -0.455351, -0.276391, -0.185934, -0.269585, 0.0, 0.0];
    let sequence_length: Vec<i32> = vec![0, 0];
    let initial_h: Vec<f32> = vec![0.0, 0.0, 0.0, 0.0];
    let expected_y: Vec<f32> = vec![0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];

    let expected_y_h: Vec<f32> = vec![0.0, 0.0, 0.0, 0.0];

    ctx.run_test(
        &x,
        batch,
        seq_length,
        &sequence_length,
        Some(&initial_h),
        (&expected_y, &expected_y_h),
    );
}

// GRUTest.TestGRUOpSingleBatchMultipleHiddenThreads
#[test]
fn test_gru_op_single_batch_multiple_hidden_threads() {
    let direction = "forward";
    let activations: Vec<&str> = vec!["Sigmoid", "Tanh"];

    let ctx = DeepCpuGruOpTestContext::with(
        direction,
        &activations,
        true,
        &[],
        &[],
        /*large_hidden*/ true,
        2,
    );

    let batch_size: i64 = 1;
    let seq_length: i64 = 1;
    let x: Vec<f32> = vec![0.1, -0.2];
    let sequence_length: Vec<i32> = vec![1];
    let initial_h: Vec<f32> = vec![0.5; 32];

    let expected_y: Vec<f32> = vec![
        0.40203816, 0.416615, 0.42689383, 0.4384251, 0.44907495, 0.40516135, 0.41381288,
        0.42811316, 0.43871057, 0.4492535, 0.40230012, 0.4171125, 0.42538297, 0.4393901,
        0.45027694, 0.40465322, 0.41432798, 0.4288454, 0.4367363, 0.4504344, 0.4025602, 0.41611364,
        0.4261415, 0.4403467, 0.44786167, 0.4049082, 0.41483915, 0.42737487, 0.43772775, 0.4516043,
        0.40203816, 0.416615,
    ];
    let expected_y_h: Vec<f32> = expected_y.clone();

    ctx.run_test(
        &x,
        batch_size,
        seq_length,
        &sequence_length,
        Some(&initial_h),
        (&expected_y, &expected_y_h),
    );
}

// GRUTest.TestGRUPositiveActivationClipping
#[test]
fn test_gru_positive_activation_clipping() {
    let direction = "forward";
    let activations: Vec<&str> = vec!["Sigmoid", "Tanh"];

    let ctx = DeepCpuGruOpTestContext::with(
        direction,
        &activations,
        true,
        &[],
        &[],
        /*large_hidden*/ true,
        2,
    );

    let batch_size: i64 = 2;
    let seq_length: i64 = 1;
    let x: Vec<f32> = vec![1000.0, 2000.0, -1e+20, -1e+10];
    let sequence_length: Vec<i32> = vec![1, 1];
    let initial_h: Vec<f32> = vec![0.25; 64];

    let mut expected_y: Vec<f32> = vec![0.0f32; 64];
    expected_y[..32].fill(0.25);
    expected_y[32..64].fill(-1.0);

    let expected_y_h: Vec<f32> = expected_y.clone();

    ctx.run_test(
        &x,
        batch_size,
        seq_length,
        &sequence_length,
        Some(&initial_h),
        (&expected_y, &expected_y_h),
    );
}

// GRUTest.TestGRUPositiveActivationAlphaBeta
#[test]
fn test_gru_positive_activation_alpha_beta() {
    let direction = "bidirectional";
    let activations: Vec<&str> = vec!["LeakyRelu", "Tanh", "Sigmoid", "ScaledTanh"];
    let alpha: Vec<f32> = vec![0.5, 2.0];
    let beta: Vec<f32> = vec![2.0];

    let input_size: i64 = 2; //  4;
    let batch_size: i64 = 1;
    let seq_length: i64 = 1;
    let x: Vec<f32> = vec![1.0, 2.0]; //  , -3.0, -4.0};

    let sequence_length: Vec<i32> = vec![1];
    let initial_h: Vec<f32> = vec![0.25; 64];

    let expected_y: Vec<f32> = vec![
        0.5891571, 0.5778919, 0.59649926, 0.5839323, 0.602661, 0.5746135, 0.59259176, 0.5811521,
        0.59987044, 0.586889, 0.58926296, 0.578087, 0.59590864, 0.5842963, 0.6031174, 0.57441115,
        0.5927961, 0.58143413, 0.599111, 0.5873279, 0.5893687, 0.57769644, 0.5962044, 0.5846587,
        0.6022022, 0.57451236, 0.593, 0.58086914, 0.59949154, 0.58776444, 0.5891571, 0.5778919,
        0.9297646, 0.92031884, 0.93135095, 0.92173606, 0.9326965, 0.9195283, 0.93056804, 0.9210624,
        0.9320594, 0.92238015, 0.9297709, 0.92033035, 0.9313182, 0.9217562, 0.9327202, 0.91951597,
        0.9305798, 0.92107844, 0.93201864, 0.9224037, 0.92977715, 0.9203073, 0.9313347, 0.9217762,
        0.9326726, 0.91952217, 0.9305914, 0.92104614, 0.93203914, 0.92242694, 0.9297646,
        0.92031884,
    ];

    let expected_y_h: Vec<f32> = expected_y.clone();

    let ctx = DeepCpuGruOpTestContext::with(
        direction,
        &activations,
        true,
        &alpha,
        &beta,
        /*large_hidden*/ true,
        input_size,
    );
    ctx.run_test(
        &x,
        batch_size,
        seq_length,
        &sequence_length,
        Some(&initial_h),
        (&expected_y, &expected_y_h),
    );
}
