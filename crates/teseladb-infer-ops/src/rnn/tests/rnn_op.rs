// Origin: 13b020cf8f5dcdc4a12aef50c5bff8c7c36e92e4be50590c9b54db1db92bbea2
//! The original's tests of `test/providers/cpu/rnn/rnn_op_test.cc`, translated (026 FR-117, FR-128): each test keeps
//! its name, opset, data and expected values; the names drop the original's product name (D-170). `DISABLED_RNN_default_attributes_and_forward_direction`, which the
//! original keeps disabled, runs here.
//! Out with their execution provider (they run only on another provider of the original):
//! RNN_ForwardDefaultActivations_OpSet22_CUDA.

use crate::tests::support::{ORIGINAL_DEFAULT_OPSET, OpTester, dims};

/// The original's `MemoryLayoutTransposeRNNInputCNTKTo…` (named after the original): the input generated as
/// `[batch_size, seq_length, input_size]`, laid out as `[seq_length, batch_size, input_size]`.
fn memory_layout_transpose_rnn_input_cntk_to_executor(
    x_data_cntk: &[f32],
    seq_length: i64,
    batch_size: i64,
    input_size: i64,
) -> Vec<f32> {
    let (seq_length, batch_size, input_size) =
        (seq_length as usize, batch_size as usize, input_size as usize);
    let mut x_data_onnx = vec![0.0f32; seq_length * batch_size * input_size];
    for seq in 0..seq_length {
        for batch in 0..batch_size {
            for feature in 0..input_size {
                x_data_onnx[(seq * batch_size + batch) * input_size + feature] =
                    x_data_cntk[(batch * seq_length + seq) * input_size + feature];
            }
        }
    }
    x_data_onnx
}

/// The original's `MemoryLayoutTransposeRNNOutputCNTKTo…` (named after the original): the output generated as
/// `[batch_size, seq_length, num_directions, hidden_size]`, laid out as
/// `[seq_length, num_directions, batch_size, hidden_size]`.
fn memory_layout_transpose_rnn_output_cntk_to_executor(
    x_data_cntk: &[f32],
    seq_length: i64,
    num_directions: i64,
    batch_size: i64,
    hidden_size: i64,
) -> Vec<f32> {
    let (seq_length, num_directions, batch_size, hidden_size) =
        (seq_length as usize, num_directions as usize, batch_size as usize, hidden_size as usize);
    let mut x_data_onnx = vec![0.0f32; seq_length * num_directions * batch_size * hidden_size];
    for seq in 0..seq_length {
        for dir in 0..num_directions {
            for batch in 0..batch_size {
                for feature in 0..hidden_size {
                    x_data_onnx[((seq * num_directions + dir) * batch_size + batch)
                        * hidden_size
                        + feature] = x_data_cntk[((batch * seq_length + seq) * num_directions
                        + dir)
                        * hidden_size
                        + feature];
                }
            }
        }
    }
    x_data_onnx
}

// RNNTest.RuntimeScalarInputRejected (fix between 1.29.0 and 1.31.1, 026 T338)
#[test]
fn runtime_scalar_input_rejected() {
    let mut test = OpTester::with_opset("RNN", 14);
    test.add_shape_to_tensor_data(false);
    test.add_attribute_int("hidden_size", 1);
    test.add_input::<f32>(&[], &[1.0]);
    test.add_input::<f32>(&[1, 1, 1], &[1.0]);
    test.add_input::<f32>(&[1, 1, 1], &[1.0]);
    test.add_output::<f32>(&[1, 1, 1, 1], &[0.0]);
    test.add_optional_output_edge::<f32>();
    test.run_expect_failure("Input X must have 3 dimensions only");
}

// RNNTest.RNN_bidirectional_bias_initial_zigged_batch
#[test]
fn rnn_bidirectional_bias_initial_zigged_batch() {
    let mut test = OpTester::with_opset("RNN", ORIGINAL_DEFAULT_OPSET);
    let num_directions: i64 = 2;
    let input_size: i64 = 2;
    let hidden_size: i64 = 3;
    let seq_length: i64 = 5;

    test.add_attribute_strings("activations", &vec!["Tanh"; num_directions as usize]);
    test.add_attribute_string("direction", "bidirectional");
    test.add_attribute_int("hidden_size", hidden_size);

    let batch_size: i64 = 2;

    let x_dims: Vec<i64> = vec![seq_length, batch_size, input_size];
    let x_data_in_batchs: Vec<f32> = vec![
        1.6464405, 2.1455681, 1.8082901, 1.6346495, 1.2709644, 1.9376824, 1.3127617, 2.675319,
        2.8909883, 1.1503246, // batch 2
        1.3079847, 0.0777787, 1.6489874, 1.3059672, 1.2611034, 0.99100447, //
        0.0, 0.0, 0.0, 0.0,
    ];
    let x_data: Vec<f32> = memory_layout_transpose_rnn_input_cntk_to_executor(
        &x_data_in_batchs,
        seq_length,
        batch_size,
        input_size,
    );
    test.add_input::<f32>(&dims(&x_dims), &x_data);

    let w_dims: Vec<i64> = vec![num_directions, hidden_size, input_size];
    let w_data: Vec<f32> = vec![
        0.4317745,
        0.37378395,
        -1.0386457,
        -0.22681296,
        0.4418987,
        0.49973935,
        0.4724829,
        -0.6336943,
        0.89542073,
        0.69698066,
        0.65118814,
        1.0828459,
    ];
    test.add_input::<f32>(&dims(&w_dims), &w_data);

    let r_dims: Vec<i64> = vec![num_directions, hidden_size, hidden_size];
    let r_data: Vec<f32> = vec![
        -0.24072374,
        -0.29326528,
        -0.9174119,
        0.5447638,
        0.53938544,
        0.79502326,
        -0.5981382,
        0.02041332,
        -0.52225035,
        -0.4292987,
        -0.14766316,
        -0.91084105,
        0.23699039,
        0.064034894,
        0.08906929,
        -0.12803128,
        -0.081178986,
        0.967533,
    ];
    test.add_input::<f32>(&dims(&r_dims), &r_data);

    let b_dims: Vec<i64> = vec![num_directions, 2 * hidden_size];
    let b_data: Vec<f32> = vec![
        -0.44529742,
        0.8009489,
        -1.0028138,
        0.0,
        0.0,
        0.0,
        0.5741237,
        0.13440208,
        -0.8574899,
        0.0,
        0.0,
        0.0,
    ];
    test.add_input::<f32>(&dims(&b_dims), &b_data);

    let sequence_lens_dims: Vec<i64> = vec![batch_size];
    let sequence_lens_data: Vec<i32> = vec![5, 3];
    test.add_input::<i32>(&dims(&sequence_lens_dims), &sequence_lens_data);

    let initial_h_dims: Vec<i64> = vec![num_directions, batch_size, hidden_size];
    let initial_h_data: Vec<f32> = vec![1.2, 1.2, 1.2, 1.2, 1.2, 1.2, 1.2, 1.2, 1.2, 1.2, 1.2, 1.2];
    test.add_input::<f32>(&dims(&initial_h_dims), &initial_h_data);

    let y_dims: Vec<i64> = vec![seq_length, num_directions, batch_size, hidden_size];
    let y_data_in_batchs: Vec<f32> = vec![
        -0.58767605,
        0.6958684,
        -0.48001164,
        -0.7169766,
        0.99646497,
        0.9980582,
        0.8678354,
        -0.9440905,
        0.8424542,
        -0.37213817,
        0.99391747,
        0.99555576,
        0.12221602,
        -0.31430662,
        -0.42285997,
        -0.62726945,
        0.988343,
        0.9956606,
        0.9173754,
        -0.922935,
        0.783965,
        -0.8701351,
        0.99671143,
        0.9990834,
        0.51060104,
        -0.9505514,
        -0.12672578,
        -0.5184748,
        0.99931973,
        0.99655205,
        // batch 2
        -0.9206312,
        0.93283325,
        -0.9361448,
        0.1513377,
        0.90150106,
        0.7494775,
        0.91569924,
        -0.9603662,
        0.89311725,
        -0.13006453,
        0.98576784,
        0.98875856,
        -0.28076148,
        -0.04275616,
        -0.7548094,
        -0.846418,
        0.9843859,
        0.96007115,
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
    ];
    let y_data: Vec<f32> = memory_layout_transpose_rnn_output_cntk_to_executor(
        &y_data_in_batchs,
        seq_length,
        num_directions,
        batch_size,
        hidden_size,
    );
    test.add_output::<f32>(&dims(&y_dims), &y_data);

    let y_h_dims: Vec<i64> = vec![num_directions, batch_size, hidden_size];
    let y_h_data: Vec<f32> = vec![
        0.51060104,
        -0.9505514,
        -0.12672578,
        -0.28076148,
        -0.04275616,
        -0.7548094,
        -0.7169766,
        0.99646497,
        0.9980582,
        0.1513377,
        0.90150106,
        0.7494775,
    ];
    test.add_output::<f32>(&dims(&y_h_dims), &y_h_data);

    // TensorRT failed on RNN tests
    test.run();
}

// Doesn't work with CUDA 11.4 on Windows. Need investigation.
// RNNTest.RNN_bidirectional_zigged_batch
#[test]
fn rnn_bidirectional_zigged_batch() {
    let mut test = OpTester::with_opset("RNN", ORIGINAL_DEFAULT_OPSET);
    let num_directions: i64 = 2;
    let input_size: i64 = 2;
    let hidden_size: i64 = 3;
    let seq_length: i64 = 5;

    test.add_attribute_strings("activations", &vec!["Tanh"; num_directions as usize]);
    test.add_attribute_string("direction", "bidirectional");
    test.add_attribute_int("hidden_size", hidden_size);

    let batch_size: i64 = 2;

    let x_dims: Vec<i64> = vec![seq_length, batch_size, input_size];
    let x_data_in_batchs: Vec<f32> = vec![
        1.6464405, 2.1455681, 1.8082901, 1.6346495, 1.2709644, 1.9376824, 1.3127617, 2.675319,
        2.8909883, 1.1503246, // batch 2
        1.3079847, 0.0777787, 1.6489874, 1.3059672, 1.2611034, 0.99100447, 0.0, 0.0, 0.0, 0.0,
    ];
    let x_data: Vec<f32> = memory_layout_transpose_rnn_input_cntk_to_executor(
        &x_data_in_batchs,
        seq_length,
        batch_size,
        input_size,
    );
    test.add_input::<f32>(&dims(&x_dims), &x_data);

    let w_dims: Vec<i64> = vec![num_directions, hidden_size, input_size];
    let w_data: Vec<f32> = vec![
        -0.68526405,
        0.3758406,
        0.13007233,
        0.6596455,
        -0.68564546,
        0.22745803,
        0.37704858,
        -0.07554399,
        -0.92860377,
        -0.014112951,
        -1.0042796,
        0.8310097,
    ];
    test.add_input::<f32>(&dims(&w_dims), &w_data);

    let r_dims: Vec<i64> = vec![num_directions, hidden_size, hidden_size];
    let r_data: Vec<f32> = vec![
        0.22057047,
        -0.25696567,
        0.93817306,
        -0.1917963,
        -0.41374302,
        -0.7637446,
        -0.96291065,
        0.09843393,
        0.049011,
        0.5654288,
        0.5002446,
        0.3364742,
        -0.80293375,
        0.5985576,
        -0.7443176,
        -0.003538545,
        -0.73175585,
        0.6563218,
    ];
    test.add_input::<f32>(&dims(&r_dims), &r_data);

    let b_dims: Vec<i64> = vec![num_directions, 2 * hidden_size];
    let b_data: Vec<f32> = vec![0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
    test.add_input::<f32>(&dims(&b_dims), &b_data);

    let sequence_lens_dims: Vec<i64> = vec![batch_size];
    let sequence_lens_data: Vec<i32> = vec![5, 3];
    test.add_input::<i32>(&dims(&sequence_lens_dims), &sequence_lens_data);

    let initial_h_dims: Vec<i64> = vec![num_directions, batch_size, hidden_size];
    let initial_h_data: Vec<f32> = vec![0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
    test.add_input::<f32>(&dims(&initial_h_dims), &initial_h_data);

    let y_dims: Vec<i64> = vec![seq_length, num_directions, batch_size, hidden_size];
    let y_data_in_batchs: Vec<f32> = vec![
        -0.3111832,
        0.9259862,
        -0.5654765,
        0.39222997,
        -0.9948924,
        0.86467457,
        -0.8980186,
        0.8900031,
        -0.46600604,
        0.38946036,
        -0.9952133,
        0.6935673,
        -0.7643759,
        0.9221809,
        0.46116444,
        0.06449185,
        -0.97850645,
        0.90903103,
        0.13221112,
        0.87366635,
        0.50636965,
        -0.09428534,
        -0.94113714,
        0.76040554,
        -0.85353446,
        0.3463374,
        -0.9398817,
        0.76291096,
        -0.99102205,
        -0.96011895,
        // batch 2
        -0.69988877,
        0.21788915,
        -0.70597935,
        0.0274523,
        -0.9431532,
        -0.60166585,
        -0.9072671,
        0.9301143,
        -0.17109135,
        0.18146965,
        -0.96685904,
        -0.23413686,
        -0.7973762,
        0.62769204,
        0.30727068,
        0.38049027,
        -0.8290378,
        -0.41610005,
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
    ];
    let y_data: Vec<f32> = memory_layout_transpose_rnn_output_cntk_to_executor(
        &y_data_in_batchs,
        seq_length,
        num_directions,
        batch_size,
        hidden_size,
    );
    test.add_output::<f32>(&dims(&y_dims), &y_data);

    let y_h_dims: Vec<i64> = vec![num_directions, batch_size, hidden_size];
    let y_h_data: Vec<f32> = vec![
        -0.85353446,
        0.3463374,
        -0.9398817,
        -0.7973762,
        0.62769204,
        0.30727068,
        0.39222997,
        -0.9948924,
        0.86467457,
        0.0274523,
        -0.9431532,
        -0.60166585,
    ];
    test.add_output::<f32>(&dims(&y_h_dims), &y_h_data);

    test.run();
}

// RNNTest.RNN_reverse_direction_zigged_batch
#[test]
fn rnn_reverse_direction_zigged_batch() {
    let mut test = OpTester::with_opset("RNN", ORIGINAL_DEFAULT_OPSET);
    let num_directions: i64 = 1;
    let input_size: i64 = 2;
    let hidden_size: i64 = 3;
    let seq_length: i64 = 5;

    test.add_attribute_strings("activations", &vec!["Tanh"; num_directions as usize]);
    test.add_attribute_string("direction", "reverse");
    test.add_attribute_int("hidden_size", hidden_size);

    let batch_size: i64 = 2;

    let x_dims: Vec<i64> = vec![seq_length, batch_size, input_size];
    let x_data_in_batchs: Vec<f32> = vec![
        0.5488135,
        0.71518934,
        0.60276335,
        0.5448832,
        0.4236548,
        0.6458941,
        0.4375872,
        0.891773,
        0.96366274,
        0.3834415,
        // batch 2
        0.417022,
        0.7203245,
        0.0001143748,
        0.30233258,
        0.14675589,
        0.09233859,
        0.0,
        0.0,
        0.0,
        0.0,
    ];
    let x_data: Vec<f32> = memory_layout_transpose_rnn_input_cntk_to_executor(
        &x_data_in_batchs,
        seq_length,
        batch_size,
        input_size,
    );
    test.add_input::<f32>(&dims(&x_dims), &x_data);

    let w_dims: Vec<i64> = vec![num_directions, hidden_size, input_size];
    let w_data: Vec<f32> =
        vec![0.6048293, 0.67304987, 0.13166776, -0.33417314, 0.66345924, -0.49411628];
    test.add_input::<f32>(&dims(&w_dims), &w_data);

    let r_dims: Vec<i64> = vec![num_directions, hidden_size, hidden_size];
    let r_data: Vec<f32> = vec![
        0.5087706,
        0.78382635,
        0.665046,
        0.8986024,
        -0.7174569,
        0.8014209,
        -0.7651714,
        -0.88981366,
        -0.48568386,
    ];
    test.add_input::<f32>(&dims(&r_dims), &r_data);

    let b_dims: Vec<i64> = vec![num_directions, 2 * hidden_size];
    let b_data: Vec<f32> = vec![0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
    test.add_input::<f32>(&dims(&b_dims), &b_data);

    let sequence_lens_dims: Vec<i64> = vec![batch_size];
    let sequence_lens_data: Vec<i32> = vec![5, 3];
    test.add_input::<i32>(&dims(&sequence_lens_dims), &sequence_lens_data);

    let initial_h_dims: Vec<i64> = vec![num_directions, batch_size, hidden_size];
    let initial_h_data: Vec<f32> = vec![0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
    test.add_input::<f32>(&dims(&initial_h_dims), &initial_h_data);

    let y_dims: Vec<i64> = vec![seq_length, num_directions, batch_size, hidden_size];
    let y_data_in_batchs: Vec<f32> = vec![
        0.87014,
        0.09402763,
        -0.54269236,
        0.3766195,
        0.28492415,
        0.15850827,
        0.8218801,
        -0.33996487,
        -0.7320742,
        0.90398145,
        0.61396617,
        -0.70602065,
        0.6862996,
        -0.00125255,
        0.4218055,
        // batch 2
        0.6480989,
        -0.19472955,
        -0.24271242,
        0.29596764,
        0.08308408,
        -0.27175695,
        0.14977546,
        -0.01153355,
        0.05169443,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
    ];
    let y_data: Vec<f32> = memory_layout_transpose_rnn_output_cntk_to_executor(
        &y_data_in_batchs,
        seq_length,
        num_directions,
        batch_size,
        hidden_size,
    );
    test.add_output::<f32>(&dims(&y_dims), &y_data);

    let y_h_dims: Vec<i64> = vec![num_directions, batch_size, hidden_size];
    let y_h_data: Vec<f32> =
        vec![0.87014, 0.09402763, -0.54269236, 0.6480989, -0.19472955, -0.24271242];
    test.add_output::<f32>(&dims(&y_h_dims), &y_h_data);

    test.run();
}

// Doesn't work with CUDA 11.4 on Windows. Need investigation.
// RNNTest.RNN_forward_direction_zigged_batch
#[test]
fn rnn_forward_direction_zigged_batch() {
    let mut test = OpTester::with_opset("RNN", ORIGINAL_DEFAULT_OPSET);
    let num_directions: i64 = 1;
    let input_size: i64 = 2;
    let hidden_size: i64 = 3;
    let seq_length: i64 = 5;

    test.add_attribute_strings("activations", &vec!["Tanh"; num_directions as usize]);
    test.add_attribute_string("direction", "forward");
    test.add_attribute_int("hidden_size", hidden_size);

    let batch_size: i64 = 2;

    let x_dims: Vec<i64> = vec![seq_length, batch_size, input_size];
    let x_data_in_batchs: Vec<f32> = vec![
        0.06116981,
        0.2629674,
        0.8093984,
        0.08003495,
        0.21000224,
        0.6577267,
        0.20081005,
        0.95461535,
        0.9381888,
        0.76034665,
        // batch 2
        0.34715694,
        0.0032335778,
        0.72840774,
        0.20933059,
        0.01131162,
        0.15063381,
        0.0,
        0.0,
        0.0,
        0.0,
    ];
    let x_data: Vec<f32> = memory_layout_transpose_rnn_input_cntk_to_executor(
        &x_data_in_batchs,
        seq_length,
        batch_size,
        input_size,
    );

    test.add_input::<f32>(&dims(&x_dims), &x_data);

    let w_dims: Vec<i64> = vec![num_directions, hidden_size, input_size];
    let w_data: Vec<f32> =
        vec![-0.49937296, -0.08286633, 0.40978807, -0.3349639, -0.40066367, -0.72275674];
    test.add_input::<f32>(&dims(&w_dims), &w_data);

    let r_dims: Vec<i64> = vec![num_directions, hidden_size, hidden_size];
    let r_data: Vec<f32> = vec![
        0.16146433,
        -0.36291042,
        0.6114981,
        -0.018460333,
        -0.19345543,
        0.35175204,
        0.84270394,
        0.94917566,
        -0.7646976,
    ];
    test.add_input::<f32>(&dims(&r_dims), &r_data);

    let b_dims: Vec<i64> = vec![num_directions, 2 * hidden_size];
    let b_data: Vec<f32> = vec![0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
    test.add_input::<f32>(&dims(&b_dims), &b_data);

    let sequence_lens_dims: Vec<i64> = vec![batch_size];
    let sequence_lens_data: Vec<i32> = vec![5, 3];
    test.add_input::<i32>(&dims(&sequence_lens_dims), &sequence_lens_data);

    let initial_h_dims: Vec<i64> = vec![num_directions, batch_size, hidden_size];
    let initial_h_data: Vec<f32> = vec![0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
    test.add_input::<f32>(&dims(&initial_h_dims), &initial_h_data);

    let y_dims: Vec<i64> = vec![seq_length, num_directions, batch_size, hidden_size];
    let y_data_in_batchs: Vec<f32> = vec![
        -0.052289963,
        -0.06293464,
        -0.21133655,
        -0.4820559,
        0.2389642,
        -0.31342113,
        -0.47428668,
        -0.2746024,
        -0.46153158,
        -0.41242903,
        -0.32563525,
        -0.7923852,
        -0.7462647,
        -0.07818383,
        -0.75139415,
        // batch 2
        -0.17190474,
        0.14024723,
        -0.14049476,
        -0.49726003,
        0.1537677,
        -0.33411318,
        -0.3439225,
        -0.1818682,
        -0.13025439,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
    ];
    let y_data: Vec<f32> = memory_layout_transpose_rnn_output_cntk_to_executor(
        &y_data_in_batchs,
        seq_length,
        num_directions,
        batch_size,
        hidden_size,
    );
    test.add_output::<f32>(&dims(&y_dims), &y_data);

    let y_h_dims: Vec<i64> = vec![num_directions, batch_size, hidden_size];
    let y_h_data: Vec<f32> =
        vec![-0.7462647, -0.07818383, -0.75139415, -0.3439225, -0.1818682, -0.13025439];
    test.add_output::<f32>(&dims(&y_h_dims), &y_h_data);

    test.run();
}

// RNNTest.RNN_bidirectional_0
#[test]
fn rnn_bidirectional_0() {
    let mut test = OpTester::with_opset("RNN", ORIGINAL_DEFAULT_OPSET);
    let num_directions: i64 = 2;
    let input_size: i64 = 2;
    let hidden_size: i64 = 3;
    let batch_size: i64 = 1;
    let seq_length: i64 = 5;

    test.add_attribute_strings("activations", &vec!["Tanh"; num_directions as usize]);
    test.add_attribute_string("direction", "bidirectional");
    test.add_attribute_int("hidden_size", hidden_size);

    let x_dims: Vec<i64> = vec![seq_length, batch_size, input_size];
    let x_data: Vec<f32> = vec![
        0.5488135, 0.71518934, 0.60276335, 0.5448832, 0.4236548, 0.6458941, 0.4375872, 0.891773,
        0.96366274, 0.3834415,
    ];

    test.add_input::<f32>(&dims(&x_dims), &x_data);

    let w_dims: Vec<i64> = vec![num_directions, hidden_size, input_size];
    let w_data: Vec<f32> = vec![
        -0.7453554, 0.21360011, 1.0782362, 0.09264173, -1.0087538, -0.9702143, 0.88425213,
        0.93182313, 0.767329, -0.541361, 0.6218195, -0.7977342,
    ];

    test.add_input::<f32>(&dims(&w_dims), &w_data);

    let r_dims: Vec<i64> = vec![num_directions, hidden_size, hidden_size];
    let r_data: Vec<f32> = vec![
        // forward
        -0.7322467,
        -0.95795155,
        -0.058495734,
        -0.7271859,
        -0.29820377,
        -0.8511499,
        -0.097570196,
        0.8227161,
        0.1396943,
        // reverse
        0.11753198,
        -0.30726218,
        0.47448817,
        -0.60847247,
        0.11959127,
        -0.15468557,
        0.18048254,
        -0.27739462,
        0.40944993,
    ];
    test.add_input::<f32>(&dims(&r_dims), &r_data);

    let b_dims: Vec<i64> = vec![num_directions, 2 * hidden_size];
    let b_data: Vec<f32> = vec![0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
    test.add_input::<f32>(&dims(&b_dims), &b_data);

    let sequence_lens_dims: Vec<i64> = vec![batch_size];
    let sequence_lens_data: Vec<i32> = vec![seq_length as i32; (batch_size) as usize];
    test.add_input::<i32>(&dims(&sequence_lens_dims), &sequence_lens_data);

    let initial_h_dims: Vec<i64> = vec![num_directions, batch_size, hidden_size];
    let initial_h_data: Vec<f32> = vec![0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
    test.add_input::<f32>(&dims(&initial_h_dims), &initial_h_data);

    let y_dims: Vec<i64> = vec![seq_length, num_directions, batch_size, hidden_size];
    let y_data: Vec<f32> = vec![
        -0.2508284,
        0.57703555,
        -0.84758246,
        0.8970815,
        -0.50691134,
        0.10560472,
        -0.57328993,
        0.8921053,
        -0.63864726,
        0.8524294,
        -0.35763535,
        0.20078957,
        -0.51920897,
        0.83700335,
        -0.33934233,
        0.8043119,
        -0.5160509,
        -0.060805645,
        -0.49105126,
        0.7492456,
        -0.5474673,
        0.8622315,
        -0.56618357,
        -0.29732516,
        -0.74539614,
        0.93210655,
        -0.63887376,
        0.83650553,
        0.4868062,
        0.28520593,
    ];
    test.add_output::<f32>(&dims(&y_dims), &y_data);

    let y_h_dims: Vec<i64> = vec![num_directions, batch_size, hidden_size];
    let y_h_data: Vec<f32> =
        vec![-0.74539614, 0.93210655, -0.63887376, 0.8970815, -0.50691134, 0.10560472];
    test.add_output::<f32>(&dims(&y_h_dims), &y_h_data);

    test.run();
}

// RNNTest.RNN_bidirectional_1
#[test]
fn rnn_bidirectional_1() {
    let mut test = OpTester::with_opset("RNN", ORIGINAL_DEFAULT_OPSET);
    let num_directions: i64 = 2;
    let input_size: i64 = 2;
    let hidden_size: i64 = 2;
    let batch_size: i64 = 1;
    let seq_length: i64 = 1;

    test.add_attribute_strings("activations", &vec!["Tanh"; num_directions as usize]);
    test.add_attribute_string("direction", "bidirectional");
    test.add_attribute_int("hidden_size", hidden_size);

    let x_dims: Vec<i64> = vec![seq_length, batch_size, input_size];
    let x_data: Vec<f32> = vec![1.0, 1.0];

    test.add_input::<f32>(&dims(&x_dims), &x_data);

    let w_dims: Vec<i64> = vec![num_directions, hidden_size, input_size];
    let w_data: Vec<f32> = vec![1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0];

    test.add_input::<f32>(&dims(&w_dims), &w_data);

    let r_dims: Vec<i64> = vec![num_directions, hidden_size, hidden_size];
    let r_data: Vec<f32> = vec![
        // forward
        1.0, 1.0, 1.0, 1.0, // reverse
        1.0, 1.0, 1.0, 1.0,
    ];
    test.add_input::<f32>(&dims(&r_dims), &r_data);

    let b_dims: Vec<i64> = vec![num_directions, 2 * hidden_size];
    let b_data: Vec<f32> = vec![0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
    test.add_input::<f32>(&dims(&b_dims), &b_data);

    let sequence_lens_dims: Vec<i64> = vec![batch_size];
    let sequence_lens_data: Vec<i32> = vec![seq_length as i32; (batch_size) as usize];
    test.add_input::<i32>(&dims(&sequence_lens_dims), &sequence_lens_data);

    let initial_h_dims: Vec<i64> = vec![num_directions, batch_size, hidden_size];
    let initial_h_data: Vec<f32> = vec![0.1, 0.2, 0.3, 0.4];
    test.add_input::<f32>(&dims(&initial_h_dims), &initial_h_data);

    let y_dims: Vec<i64> = vec![seq_length, num_directions, batch_size, hidden_size];
    let y_data: Vec<f32> = vec![0.9800964, 0.9800964, 0.99100745, 0.99100745];
    test.add_output::<f32>(&dims(&y_dims), &y_data);

    let y_h_dims: Vec<i64> = vec![num_directions, batch_size, hidden_size];
    let y_h_data: Vec<f32> = vec![0.9800964, 0.9800964, 0.99100745, 0.99100745];
    test.add_output::<f32>(&dims(&y_h_dims), &y_h_data);

    test.run();
}

/// The original's `RNNOutputOption`: which outputs a run of the test asks for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RnnOutputOption {
    Y,
    YH,
    Both,
}

// RNNTest.DISABLED_RNN_default_attributes_and_forward_direction (disabled in the original, run here)
#[test]
fn rnn_default_attributes_and_forward_direction() {
    let num_directions: i64 = 1;
    let input_size: i64 = 2;
    let hidden_size: i64 = 3;
    let batch_size: i64 = 1;
    let seq_length: i64 = 5;

    // In case of use_default, attributes, inputs or outputs are not set.
    // Otherwise they are set (with values may or may not be the same as ONNX default values).
    let run_test = |mut test: OpTester, use_default: bool, output_option: RnnOutputOption| {
        let x_dims: Vec<i64> = vec![seq_length, batch_size, input_size];
        let x_data: Vec<f32> = vec![
            0.06116981, 0.2629674, 0.8093984, 0.08003495, 0.21000224, 0.6577267, 0.20081005,
            0.95461535, 0.9381888, 0.76034665,
        ];

        test.add_input::<f32>(&dims(&x_dims), &x_data);

        let w_dims: Vec<i64> = vec![num_directions, hidden_size, input_size];
        let w_data: Vec<f32> =
            vec![-0.49937296, -0.08286633, 0.40978807, -0.3349639, -0.40066367, -0.72275674];
        test.add_input::<f32>(&dims(&w_dims), &w_data);

        let r_dims: Vec<i64> = vec![num_directions, hidden_size, hidden_size];
        let r_data: Vec<f32> = vec![
            0.16146433,
            -0.36291042,
            0.6114981,
            -0.018460333,
            -0.19345543,
            0.35175204,
            0.84270394,
            0.94917566,
            -0.7646976,
        ];
        test.add_input::<f32>(&dims(&r_dims), &r_data);

        if use_default {
            let b_dims: Vec<i64> = vec![num_directions, 2 * hidden_size];
            let b_data: Vec<f32> = vec![0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
            test.add_input::<f32>(&dims(&b_dims), &b_data);

            let sequence_lens_dims: Vec<i64> = vec![batch_size];
            let sequence_lens_data: Vec<i32> = vec![seq_length as i32; (batch_size) as usize];
            test.add_input::<i32>(&dims(&sequence_lens_dims), &sequence_lens_data);

            let initial_h_dims: Vec<i64> = vec![num_directions, batch_size, hidden_size];
            let initial_h_data: Vec<f32> = vec![0.0, 0.0, 0.0];
            test.add_input::<f32>(&dims(&initial_h_dims), &initial_h_data);
        } else {
            test.add_optional_input_edge::<f32>();
            test.add_optional_input_edge::<i32>();
            test.add_optional_input_edge::<f32>();
        }

        if output_option == RnnOutputOption::Y || output_option == RnnOutputOption::Both {
            let y_dims: Vec<i64> = vec![seq_length, num_directions, batch_size, hidden_size];
            let y_data: Vec<f32> = vec![
                -0.05228996,
                -0.06293464,
                -0.21133657,
                -0.48205593,
                0.23896417,
                -0.31342113,
                -0.47428668,
                -0.27460238,
                -0.4615316,
                -0.41242906,
                -0.32563525,
                -0.79238516,
                -0.74626476,
                -0.07818383,
                -0.75139415,
            ];
            test.add_output::<f32>(&dims(&y_dims), &y_data);
        } else {
            test.add_optional_output_edge::<f32>();
        }

        if output_option == RnnOutputOption::YH || output_option == RnnOutputOption::Both {
            let y_h_dims: Vec<i64> = vec![num_directions, batch_size, hidden_size];
            let y_h_data: Vec<f32> = vec![-0.74626476, -0.07818383, -0.75139415];
            test.add_output::<f32>(&dims(&y_h_dims), &y_h_data);
        } else {
            test.add_optional_output_edge::<f32>();
        }

        test.run();
    };

    {
        let mut test_use_default = OpTester::with_opset("RNN", ORIGINAL_DEFAULT_OPSET);
        test_use_default.add_attribute_int("hidden_size", hidden_size);
        run_test(test_use_default, true, RnnOutputOption::Y);
    }

    {
        let mut test_use_default = OpTester::with_opset("RNN", ORIGINAL_DEFAULT_OPSET);
        test_use_default.add_attribute_int("hidden_size", hidden_size);
        run_test(test_use_default, true, RnnOutputOption::YH);
    }

    {
        let mut test_use_default = OpTester::with_opset("RNN", ORIGINAL_DEFAULT_OPSET);
        test_use_default.add_attribute_int("hidden_size", hidden_size);
        run_test(test_use_default, true, RnnOutputOption::Both);
    }

    {
        let mut test_do_not_use_default = OpTester::with_opset("RNN", ORIGINAL_DEFAULT_OPSET);
        test_do_not_use_default
            .add_attribute_strings("activations", &vec!["Tanh"; num_directions as usize]);
        test_do_not_use_default.add_attribute_string("direction", "forward");
        test_do_not_use_default.add_attribute_int("hidden_size", hidden_size);

        run_test(test_do_not_use_default, false, RnnOutputOption::Y);
    }
    {
        let mut test_do_not_use_default = OpTester::with_opset("RNN", ORIGINAL_DEFAULT_OPSET);
        test_do_not_use_default
            .add_attribute_strings("activations", &vec!["Tanh"; num_directions as usize]);
        test_do_not_use_default.add_attribute_string("direction", "forward");
        test_do_not_use_default.add_attribute_int("hidden_size", hidden_size);
        run_test(test_do_not_use_default, false, RnnOutputOption::YH);
    }

    {
        let mut test_do_not_use_default = OpTester::with_opset("RNN", ORIGINAL_DEFAULT_OPSET);
        test_do_not_use_default
            .add_attribute_strings("activations", &vec!["Tanh"; num_directions as usize]);
        test_do_not_use_default.add_attribute_string("direction", "forward");
        test_do_not_use_default.add_attribute_int("hidden_size", hidden_size);
        run_test(test_do_not_use_default, false, RnnOutputOption::Both);
    }
}

// RNNTest.RNN_reverse_direction
#[test]
fn rnn_reverse_direction() {
    let num_directions: i64 = 1;
    let input_size: i64 = 2;
    let hidden_size: i64 = 3;
    let batch_size: i64 = 1;
    let seq_length: i64 = 5;

    // In case of use_default, attributes, inputs or outputs are not set.
    // Otherwise they are set (with values may or may not be the same as ONNX default values).
    let run_test = |mut test: OpTester, use_default: bool, output_option: RnnOutputOption| {
        let x_dims: Vec<i64> = vec![seq_length, batch_size, input_size];
        let x_data: Vec<f32> = vec![
            0.5488135, 0.71518934, 0.60276335, 0.5448832, 0.4236548, 0.6458941, 0.4375872,
            0.891773, 0.96366274, 0.3834415,
        ];
        test.add_input::<f32>(&dims(&x_dims), &x_data);

        let w_dims: Vec<i64> = vec![num_directions, hidden_size, input_size];
        let w_data: Vec<f32> =
            vec![-0.7453554, 0.21360011, 1.0782362, 0.09264173, -1.0087538, -0.9702143];
        test.add_input::<f32>(&dims(&w_dims), &w_data);

        let r_dims: Vec<i64> = vec![num_directions, hidden_size, hidden_size];
        let r_data: Vec<f32> = vec![
            -0.7322467,
            -0.95795155,
            -0.058495734,
            -0.7271859,
            -0.29820377,
            -0.8511499,
            -0.097570196,
            0.8227161,
            0.1396943,
        ];
        test.add_input::<f32>(&dims(&r_dims), &r_data);

        if !use_default {
            let b_dims: Vec<i64> = vec![num_directions, 2 * hidden_size];
            let b_data: Vec<f32> = vec![0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
            test.add_input::<f32>(&dims(&b_dims), &b_data);

            let sequence_lens_dims: Vec<i64> = vec![batch_size];
            let sequence_lens_data: Vec<i32> = vec![seq_length as i32; (batch_size) as usize];
            test.add_input::<i32>(&dims(&sequence_lens_dims), &sequence_lens_data);

            let initial_h_dims: Vec<i64> = vec![num_directions, batch_size, hidden_size];
            let initial_h_data: Vec<f32> = vec![0.0, 0.0, 0.0];
            test.add_input::<f32>(&dims(&initial_h_dims), &initial_h_data);
        } else {
            test.add_optional_input_edge::<f32>();
            test.add_optional_input_edge::<i32>();
            test.add_optional_input_edge::<f32>();
        }

        let y_dims: Vec<i64> = vec![seq_length, num_directions, batch_size, hidden_size];
        let y_data: Vec<f32> = vec![
            -0.5539764,
            0.83026606,
            -0.5147122,
            -0.5535822,
            0.8341592,
            -0.44313878,
            -0.6082841,
            0.7894858,
            -0.34582433,
            -0.40591392,
            0.89962566,
            -0.6186048,
            -0.56242156,
            0.7911801,
            -0.872658,
        ];
        if output_option == RnnOutputOption::Y || output_option == RnnOutputOption::Both {
            test.add_output::<f32>(&dims(&y_dims), &y_data);
        } else {
            test.add_optional_output_edge::<f32>();
        }

        let y_h_dims: Vec<i64> = vec![num_directions, batch_size, hidden_size];
        let y_h_data: Vec<f32> = vec![-0.5539764, 0.83026606, -0.5147122];
        if output_option == RnnOutputOption::YH || output_option == RnnOutputOption::Both {
            test.add_output::<f32>(&dims(&y_h_dims), &y_h_data);
        } else {
            test.add_optional_output_edge::<f32>();
        }

        test.run();
    };

    // TODO: bring in these tests
    {
        let mut test_use_default = OpTester::with_opset("RNN", ORIGINAL_DEFAULT_OPSET);
        test_use_default.add_attribute_string("direction", "reverse");
        test_use_default.add_attribute_int("hidden_size", hidden_size);
        run_test(test_use_default, true, RnnOutputOption::Y);
    }
    {
        let mut test_use_default = OpTester::with_opset("RNN", ORIGINAL_DEFAULT_OPSET);
        test_use_default.add_attribute_string("direction", "reverse");
        test_use_default.add_attribute_int("hidden_size", hidden_size);
        run_test(test_use_default, true, RnnOutputOption::YH);
    }

    {
        let mut test_use_default = OpTester::with_opset("RNN", ORIGINAL_DEFAULT_OPSET);
        test_use_default.add_attribute_string("direction", "reverse");
        test_use_default.add_attribute_int("hidden_size", hidden_size);
        run_test(test_use_default, true, RnnOutputOption::Both);
    }

    {
        let mut test_do_not_use_default = OpTester::with_opset("RNN", ORIGINAL_DEFAULT_OPSET);
        test_do_not_use_default
            .add_attribute_strings("activations", &vec!["Tanh"; num_directions as usize]);
        test_do_not_use_default.add_attribute_string("direction", "reverse");
        test_do_not_use_default.add_attribute_int("hidden_size", hidden_size);
        run_test(test_do_not_use_default, false, RnnOutputOption::Y);
    }
    {
        let mut test_do_not_use_default = OpTester::with_opset("RNN", ORIGINAL_DEFAULT_OPSET);
        test_do_not_use_default
            .add_attribute_strings("activations", &vec!["Tanh"; num_directions as usize]);
        test_do_not_use_default.add_attribute_string("direction", "reverse");
        test_do_not_use_default.add_attribute_int("hidden_size", hidden_size);
        run_test(test_do_not_use_default, false, RnnOutputOption::YH);
    }
    {
        let mut test_do_not_use_default = OpTester::with_opset("RNN", ORIGINAL_DEFAULT_OPSET);
        test_do_not_use_default
            .add_attribute_strings("activations", &vec!["Tanh"; num_directions as usize]);
        test_do_not_use_default.add_attribute_string("direction", "reverse");
        test_do_not_use_default.add_attribute_int("hidden_size", hidden_size);
        run_test(test_do_not_use_default, false, RnnOutputOption::Both);
    }
}

// RNNTest.RNN_invalid_sequence_lens
#[test]
fn rnn_invalid_sequence_lens() {
    // The original skips it on another provider only.
    let num_directions: i64 = 1;
    let input_size: i64 = 2;
    let hidden_size: i64 = 3;
    let batch_size: i64 = 2;
    let seq_length: i64 = 3;

    let run_test = |sequence_lens: Vec<i32>, error_msg: &str| {
        let mut test = OpTester::with_opset("RNN", ORIGINAL_DEFAULT_OPSET);

        test.add_attribute_strings("activations", &vec!["Tanh"; num_directions as usize]);
        test.add_attribute_string("direction", "forward");
        test.add_attribute_int("hidden_size", hidden_size);

        let x_dims: Vec<i64> = vec![seq_length, batch_size, input_size];
        let x_data: Vec<f32> = vec![0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8, 0.9, 0.11, 0.12, 0.13];

        test.add_input::<f32>(&dims(&x_dims), &x_data);

        let w_dims: Vec<i64> = vec![num_directions, hidden_size, input_size];
        let w_data: Vec<f32> = vec![-0.1, 0.2, 1.0, -2.0, -1.0, 3.0];

        test.add_input::<f32>(&dims(&w_dims), &w_data);

        let r_dims: Vec<i64> = vec![num_directions, hidden_size, hidden_size];
        let r_data: Vec<f32> = vec![0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
        test.add_input::<f32>(&dims(&r_dims), &r_data);

        let b_dims: Vec<i64> = vec![num_directions, 2 * hidden_size];
        let b_data: Vec<f32> = vec![0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
        test.add_input::<f32>(&dims(&b_dims), &b_data);

        // let sequence_lens_dims: Vec<i64> = vec![batch_size];
        let sequence_lens_dims: Vec<i64> = vec![sequence_lens.len() as i64];
        test.add_input::<i32>(&dims(&sequence_lens_dims), &sequence_lens);

        let initial_h_dims: Vec<i64> = vec![num_directions, batch_size, hidden_size];
        let initial_h_data: Vec<f32> = vec![0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
        test.add_input::<f32>(&dims(&initial_h_dims), &initial_h_data);

        // Y
        test.add_optional_output_edge::<f32>();

        let y_h_dims: Vec<i64> = vec![num_directions, batch_size, hidden_size];
        let y_h_data: Vec<f32> = vec![0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
        test.add_output::<f32>(&dims(&y_h_dims), &y_h_data);

        // the CUDA RNN version allows the invalid sequence lengths, so disable testing on CUDA and TensorRT
        test.run_expect_failure(error_msg);
    };

    // should batch batch_size to be valid
    let invalid_num_seq_len_entries: Vec<i32> = vec![5; (batch_size - 1) as usize];

    run_test(invalid_num_seq_len_entries, "Input sequence_lens must have shape {2}. Actual:{1}");

    // 5 exceeds seq_length (3)
    let bad_seq_len_entry: Vec<i32> = vec![0, 5];
    run_test(
        bad_seq_len_entry,
        "Invalid value/s in sequence_lens. All values must be >= 0 and <= seq_length.",
    );
}

// RNNTest.RNN_bidirectional_with_sequence_lens
#[test]
fn rnn_bidirectional_with_sequence_lens() {
    // values copied from WinML RNN test
    let num_directions: i64 = 2;
    let input_size: i64 = 2;
    let hidden_size: i64 = 4;
    let batch_size: i64 = 3;
    let seq_length: i64 = 2;

    let mut test = OpTester::with_opset("RNN", ORIGINAL_DEFAULT_OPSET);

    test.add_attribute_strings("activations", &["Relu", "Tanh"]);
    test.add_attribute_string("direction", "bidirectional");
    test.add_attribute_int("hidden_size", hidden_size);

    let x_dims: Vec<i64> = vec![seq_length, batch_size, input_size];
    let x_data: Vec<f32> = vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 3.0, 1.0, 4.0, 4.0, 6.0, 3.0];

    test.add_input::<f32>(&dims(&x_dims), &x_data);

    let w_dims: Vec<i64> = vec![num_directions, hidden_size, input_size];
    let w_data: Vec<f32> =
        vec![0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.5, 0.6, 0.7, 0.3, 0.8, 0.4, 0.9, 0.5, 0.1, 0.6];

    test.add_input::<f32>(&dims(&w_dims), &w_data);

    let r_dims: Vec<i64> = vec![num_directions, hidden_size, hidden_size];
    let r_data: Vec<f32> = vec![
        0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.2, 0.2,
        0.2, 0.2, 0.2, 0.2, 0.2, 0.2, 0.2, 0.2, 0.2, 0.2, 0.2, 0.2, 0.2, 0.2,
    ];
    test.add_input::<f32>(&dims(&r_dims), &r_data);

    let b_dims: Vec<i64> = vec![num_directions, 2 * hidden_size];
    let b_data: Vec<f32> =
        vec![0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1];
    test.add_input::<f32>(&dims(&b_dims), &b_data);

    let sequence_lens_dims: Vec<i64> = vec![batch_size];
    let sequence_len_data: Vec<i32> = vec![1, 2, 2];
    test.add_input::<i32>(&dims(&sequence_lens_dims), &sequence_len_data);

    // Y
    let y_dims: Vec<i64> = vec![seq_length, num_directions, batch_size, hidden_size];
    let y_data: Vec<f32> = vec![
        0.7, 1.3000001, 1.9000001, 1.9000001, 1.3000001, 2.7, 4.1, 4.1, 1.9000001, 4.1, 6.3, 6.3,
        0.90514827, 0.94680595, 0.97045195, 0.90514827, 0.99963105, 0.9999089, 0.9999776,
        0.9987755, 0.9999933, 0.9999993, 1.0, 0.9999254, 0.0, 0.0, 0.0, 0.0, 2.6200001, 4.2200003,
        5.8199997, 5.8199997, 3.2600002, 5.0600004, 6.86, 6.86, 0.0, 0.0, 0.0, 0.0, 0.99955046,
        0.99990916, 0.99998164, 0.99505484, 0.9999502, 0.99999166, 0.99999857, 0.9890275,
    ];

    test.add_output::<f32>(&dims(&y_dims), &y_data);

    let y_h_dims: Vec<i64> = vec![num_directions, batch_size, hidden_size];
    let y_h_data: Vec<f32> = vec![
        0.7, 1.3000001, 1.9000001, 1.9000001, 2.6200001, 4.2200003, 5.8199997, 5.8199997,
        3.2600002, 5.0600004, 6.86, 6.86, 0.90514827, 0.94680595, 0.97045195, 0.90514827,
        0.99963105, 0.9999089, 0.9999776, 0.9987755, 0.9999933, 0.9999993, 1.0, 0.9999254,
    ];

    test.add_output::<f32>(&dims(&y_h_dims), &y_h_data);

    test.run();
}

// RNNTest.RNN_with_invalid_activation_load_failure
#[test]
fn rnn_with_invalid_activation_load_failure() {
    let mut test = OpTester::with_opset("RNN", ORIGINAL_DEFAULT_OPSET);
    let num_directions: i64 = 1;
    let input_size: i64 = 1;
    let hidden_size: i64 = 1;
    let seq_length: i64 = 1;

    test.add_attribute_strings("activations", &vec!["Invalid_activation"; num_directions as usize]);
    test.add_attribute_string("direction", "reverse");
    test.add_attribute_int("hidden_size", hidden_size);

    let batch_size: i64 = 1;

    let x_dims: Vec<i64> = vec![seq_length, batch_size, input_size];
    let x_data: Vec<f32> = vec![0.0];
    test.add_input::<f32>(&dims(&x_dims), &x_data);

    let w_dims: Vec<i64> = vec![num_directions, hidden_size, input_size];
    let w_data: Vec<f32> = vec![0.0];
    test.add_input::<f32>(&dims(&w_dims), &w_data);

    let r_dims: Vec<i64> = vec![num_directions, hidden_size, hidden_size];
    let r_data: Vec<f32> = vec![0.0];
    test.add_input::<f32>(&dims(&r_dims), &r_data);

    let y_dims: Vec<i64> = vec![seq_length, num_directions, batch_size, hidden_size];
    let y_data: Vec<f32> = vec![0.0];
    test.add_output::<f32>(&dims(&y_dims), &y_data);

    test.run_expect_failure("RNN op: Invalid activation attribute - Invalid_activation");
}

/// The original's `RunRnnActivationParametersTest`.
fn run_rnn_activation_parameters_test(
    activations: &[&str],
    add_activation_alpha: bool,
    activation_alpha: &[f32],
    add_activation_beta: bool,
    activation_beta: &[f32],
    expected_output: &[f32],
) {
    let mut test = OpTester::with_opset("RNN", ORIGINAL_DEFAULT_OPSET);
    let num_directions: i64 = activations.len() as i64;
    let input_size: i64 = 1;
    let hidden_size: i64 = 1;
    let seq_length: i64 = 1;
    let batch_size: i64 = 1;

    test.add_attribute_strings("activations", activations);
    test.add_attribute_string(
        "direction",
        if num_directions == 2 { "bidirectional" } else { "forward" },
    );
    test.add_attribute_int("hidden_size", hidden_size);
    if add_activation_alpha {
        test.add_attribute_floats("activation_alpha", activation_alpha);
    }
    if add_activation_beta {
        test.add_attribute_floats("activation_beta", activation_beta);
    }

    let x_dims: Vec<i64> = vec![seq_length, batch_size, input_size];
    let x_data: Vec<f32> = vec![1.0];
    test.add_input::<f32>(&dims(&x_dims), &x_data);

    let w_dims: Vec<i64> = vec![num_directions, hidden_size, input_size];
    let w_data: Vec<f32> = vec![-1.0; num_directions as usize];
    test.add_input::<f32>(&dims(&w_dims), &w_data);

    let r_dims: Vec<i64> = vec![num_directions, hidden_size, hidden_size];
    let r_data: Vec<f32> = vec![0.0; num_directions as usize];
    test.add_input::<f32>(&dims(&r_dims), &r_data);

    let y_dims: Vec<i64> = vec![seq_length, num_directions, batch_size, hidden_size];
    test.add_output::<f32>(&dims(&y_dims), expected_output);

    let y_h_dims: Vec<i64> = vec![num_directions, batch_size, hidden_size];
    test.add_output::<f32>(&dims(&y_h_dims), expected_output);

    test.run();
}

// RNNTest.RNN_mixed_activations_consume_only_required_alpha_beta
#[test]
fn rnn_mixed_activations_consume_only_required_alpha_beta() {
    run_rnn_activation_parameters_test(
        &["HardSigmoid", "Tanh"],
        true,
        &[0.2],
        true,
        &[0.5],
        &[0.3, -0.7615942],
    );
}

// RNNTest.RNN_empty_activation_parameters_use_activation_defaults
#[test]
fn rnn_empty_activation_parameters_use_activation_defaults() {
    run_rnn_activation_parameters_test(&["HardSigmoid"], true, &[], true, &[], &[0.3]);
}

// RNNTest.RNN_missing_activation_alpha_uses_activation_default
#[test]
fn rnn_missing_activation_alpha_uses_activation_default() {
    run_rnn_activation_parameters_test(&["LeakyRelu"], false, &[], false, &[], &[-0.01]);
}

// RNNTest.RNN_extra_activation_parameter_entries_are_ignored
#[test]
fn rnn_extra_activation_parameter_entries_are_ignored() {
    run_rnn_activation_parameters_test(
        &["HardSigmoid", "HardSigmoid"],
        true,
        &[0.1, 0.2, 0.3],
        true,
        &[0.5, 0.6, 0.7],
        &[0.4, 0.4],
    );
}

// Test that seq_length == 0 produces zero-filled Y and Y_h without crashing.
// RNNTest.RNN_seq_length_zero
#[test]
fn rnn_seq_length_zero() {
    let mut test = OpTester::with_opset("RNN", ORIGINAL_DEFAULT_OPSET);
    let num_directions: i64 = 1;
    let input_size: i64 = 2;
    let hidden_size: i64 = 3;
    let batch_size: i64 = 2;
    let seq_length: i64 = 0;

    test.add_attribute_strings("activations", &vec!["Tanh"; num_directions as usize]);
    test.add_attribute_string("direction", "forward");
    test.add_attribute_int("hidden_size", hidden_size);

    let x_dims: Vec<i64> = vec![seq_length, batch_size, input_size];
    let x_data: Vec<f32> = vec![];
    test.add_input::<f32>(&dims(&x_dims), &x_data);

    let w_dims: Vec<i64> = vec![num_directions, hidden_size, input_size];
    let w_data: Vec<f32> = vec![-0.1, 0.2, 1.0, -2.0, -1.0, 3.0];
    test.add_input::<f32>(&dims(&w_dims), &w_data);

    let r_dims: Vec<i64> = vec![num_directions, hidden_size, hidden_size];
    let r_data: Vec<f32> = vec![0.0; (hidden_size * hidden_size) as usize];
    test.add_input::<f32>(&dims(&r_dims), &r_data);

    // Y: shape [0, 1, 2, 3] -> empty
    let y_dims: Vec<i64> = vec![seq_length, num_directions, batch_size, hidden_size];
    let y_data: Vec<f32> = vec![];
    test.add_output::<f32>(&dims(&y_dims), &y_data);

    // Y_h: shape [1, 2, 3] -> all zeros
    let y_h_dims: Vec<i64> = vec![num_directions, batch_size, hidden_size];
    let y_h_data: Vec<f32> = vec![0.0; (num_directions * batch_size * hidden_size) as usize];
    test.add_output::<f32>(&dims(&y_h_dims), &y_h_data);
    test.run();
}

// Test that per-batch sequence_lens containing 0 produces zero-filled Y_h for those batches.
// RNNTest.RNN_forward_sequence_lens_with_zero
#[test]
fn rnn_forward_sequence_lens_with_zero() {
    let mut test = OpTester::with_opset("RNN", ORIGINAL_DEFAULT_OPSET);
    let num_directions: i64 = 1;
    let input_size: i64 = 2;
    let hidden_size: i64 = 3;
    let batch_size: i64 = 2;
    let seq_length: i64 = 2;

    test.add_attribute_strings("activations", &vec!["Tanh"; num_directions as usize]);
    test.add_attribute_string("direction", "forward");
    test.add_attribute_int("hidden_size", hidden_size);

    // X shape: [seq_length=2, batch_size=2, input_size=2]
    let x_dims: Vec<i64> = vec![seq_length, batch_size, input_size];
    let x_data: Vec<f32> = vec![0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8];
    test.add_input::<f32>(&dims(&x_dims), &x_data);

    let w_dims: Vec<i64> = vec![num_directions, hidden_size, input_size];
    let w_data: Vec<f32> = vec![-0.1, 0.2, 1.0, -2.0, -1.0, 3.0];
    test.add_input::<f32>(&dims(&w_dims), &w_data);

    let r_dims: Vec<i64> = vec![num_directions, hidden_size, hidden_size];
    let r_data: Vec<f32> = vec![0.0; (hidden_size * hidden_size) as usize];
    test.add_input::<f32>(&dims(&r_dims), &r_data);

    let b_dims: Vec<i64> = vec![num_directions, 2 * hidden_size];
    let b_data: Vec<f32> = vec![0.0; (2 * hidden_size) as usize];
    test.add_input::<f32>(&dims(&b_dims), &b_data);

    // batch 0 has sequence_lens=2, batch 1 has sequence_lens=0
    let sequence_lens_dims: Vec<i64> = vec![batch_size];
    let sequence_lens_data: Vec<i32> = vec![2, 0];
    test.add_input::<i32>(&dims(&sequence_lens_dims), &sequence_lens_data);

    let initial_h_dims: Vec<i64> = vec![num_directions, batch_size, hidden_size];
    let initial_h_data: Vec<f32> = vec![0.0; (num_directions * batch_size * hidden_size) as usize];
    test.add_input::<f32>(&dims(&initial_h_dims), &initial_h_data);

    // Y output is optional; skip it to keep test simple.
    test.add_optional_output_edge::<f32>();

    // Y_h: shape [1, 2, 3]
    // batch 0 gets the result of forward pass at last time step (seq_length-1=1).
    // batch 1 has sequence_lens=0 so Y_h should be zero.
    //
    // For batch 0:
    //   time_step 0: X=[0.1, 0.2], Y = tanh(X * W^T) = tanh([-0.1*0.1+0.2*0.2, 1*0.1-2*0.2, -1*0.1+3*0.2])
    //                = tanh([0.03, -0.3, 0.5])
    //   time_step 1: X=[0.5, 0.6], Y = tanh(X * W^T + H_prev * R^T)
    //                R is zero, so Y = tanh([-0.1*0.5+0.2*0.6, 1*0.5-2*0.6, -1*0.5+3*0.6])
    //                = tanh([0.07, -0.7, 1.3])
    let y_h_batch0_f0: f32 = f32::tanh(0.07);
    let y_h_batch0_f1: f32 = f32::tanh(-0.7);
    let y_h_batch0_f2: f32 = f32::tanh(1.3);

    let y_h_dims: Vec<i64> = vec![num_directions, batch_size, hidden_size];
    let y_h_data: Vec<f32> = vec![y_h_batch0_f0, y_h_batch0_f1, y_h_batch0_f2, 0.0, 0.0, 0.0];
    test.add_output::<f32>(&dims(&y_h_dims), &y_h_data);
    test.run();
}

// Test reverse RNN with all-zero sequence_lens and non-zero initial_h.
// The bug: reverse direction with sequence_lens=0 would return initial_h instead of zero-filling.
// RNNTest.RNN_reverse_sequence_lens_all_zero
#[test]
fn rnn_reverse_sequence_lens_all_zero() {
    let mut test = OpTester::with_opset("RNN", ORIGINAL_DEFAULT_OPSET);
    let num_directions: i64 = 1;
    let input_size: i64 = 2;
    let hidden_size: i64 = 3;
    let batch_size: i64 = 2;
    let seq_length: i64 = 2;

    test.add_attribute_strings("activations", &vec!["Tanh"; num_directions as usize]);
    test.add_attribute_string("direction", "reverse");
    test.add_attribute_int("hidden_size", hidden_size);

    let x_dims: Vec<i64> = vec![seq_length, batch_size, input_size];
    let x_data: Vec<f32> = vec![0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8];
    test.add_input::<f32>(&dims(&x_dims), &x_data);

    let w_dims: Vec<i64> = vec![num_directions, hidden_size, input_size];
    let w_data: Vec<f32> = vec![-0.1, 0.2, 1.0, -2.0, -1.0, 3.0];
    test.add_input::<f32>(&dims(&w_dims), &w_data);

    let r_dims: Vec<i64> = vec![num_directions, hidden_size, hidden_size];
    let r_data: Vec<f32> = vec![0.0; (hidden_size * hidden_size) as usize];
    test.add_input::<f32>(&dims(&r_dims), &r_data);

    let b_dims: Vec<i64> = vec![num_directions, 2 * hidden_size];
    let b_data: Vec<f32> = vec![0.0; (2 * hidden_size) as usize];
    test.add_input::<f32>(&dims(&b_dims), &b_data);

    // All batches have sequence_lens=0
    let sequence_lens_dims: Vec<i64> = vec![batch_size];
    let sequence_lens_data: Vec<i32> = vec![0, 0];
    test.add_input::<i32>(&dims(&sequence_lens_dims), &sequence_lens_data);

    // Non-zero initial_h to detect if the bug returns initial_h instead of zeros.
    let initial_h_dims: Vec<i64> = vec![num_directions, batch_size, hidden_size];
    let initial_h_data: Vec<f32> = vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0];
    test.add_input::<f32>(&dims(&initial_h_dims), &initial_h_data);

    test.add_optional_output_edge::<f32>();

    // Y_h must be all zeros despite non-zero initial_h (sequence_lens=0 means no output).
    let y_h_dims: Vec<i64> = vec![num_directions, batch_size, hidden_size];
    let y_h_data: Vec<f32> = vec![0.0; (num_directions * batch_size * hidden_size) as usize];
    test.add_output::<f32>(&dims(&y_h_dims), &y_h_data);
    test.run();
}

// Test reverse RNN with mixed sequence_lens (0 and non-zero) and non-zero initial_h.
// RNNTest.RNN_reverse_sequence_lens_mixed_zero
#[test]
fn rnn_reverse_sequence_lens_mixed_zero() {
    let mut test = OpTester::with_opset("RNN", ORIGINAL_DEFAULT_OPSET);
    let num_directions: i64 = 1;
    let input_size: i64 = 2;
    let hidden_size: i64 = 3;
    let batch_size: i64 = 2;
    let seq_length: i64 = 2;

    test.add_attribute_strings("activations", &vec!["Tanh"; num_directions as usize]);
    test.add_attribute_string("direction", "reverse");
    test.add_attribute_int("hidden_size", hidden_size);

    // X shape: [seq_length=2, batch_size=2, input_size=2]
    let x_dims: Vec<i64> = vec![seq_length, batch_size, input_size];
    let x_data: Vec<f32> = vec![0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8];
    test.add_input::<f32>(&dims(&x_dims), &x_data);

    let w_dims: Vec<i64> = vec![num_directions, hidden_size, input_size];
    let w_data: Vec<f32> = vec![-0.1, 0.2, 1.0, -2.0, -1.0, 3.0];
    test.add_input::<f32>(&dims(&w_dims), &w_data);

    let r_dims: Vec<i64> = vec![num_directions, hidden_size, hidden_size];
    let r_data: Vec<f32> = vec![0.0; (hidden_size * hidden_size) as usize];
    test.add_input::<f32>(&dims(&r_dims), &r_data);

    let b_dims: Vec<i64> = vec![num_directions, 2 * hidden_size];
    let b_data: Vec<f32> = vec![0.0; (2 * hidden_size) as usize];
    test.add_input::<f32>(&dims(&b_dims), &b_data);

    // batch 0 has sequence_lens=2 (full), batch 1 has sequence_lens=0
    let sequence_lens_dims: Vec<i64> = vec![batch_size];
    let sequence_lens_data: Vec<i32> = vec![2, 0];
    test.add_input::<i32>(&dims(&sequence_lens_dims), &sequence_lens_data);

    // Non-zero initial_h so that the bug (returning initial_h for batch 1) is detectable.
    let initial_h_dims: Vec<i64> = vec![num_directions, batch_size, hidden_size];
    let initial_h_data: Vec<f32> = vec![0.5, -0.5, 0.1, 1.0, 2.0, 3.0];
    test.add_input::<f32>(&dims(&initial_h_dims), &initial_h_data);

    test.add_optional_output_edge::<f32>();

    // Y_h: shape [1, 2, 3]
    // Reverse direction processes time steps from seq_length-1 down to 0.
    // For batch 0 (seq_len=2): Y_h = Y at time_step 0 (the last processed step in reverse).
    //   time_step 1 (first in reverse): Y = tanh(X[1,0]*W^T + initial_h*R^T)
    //     R=0, so Y = tanh([-0.1*0.5+0.2*0.6, 1*0.5-2*0.6, -1*0.5+3*0.6]) = tanh([0.07, -0.7, 1.3])
    //   time_step 0 (second in reverse): Y = tanh(X[0,0]*W^T + H_prev*R^T)
    //     R=0, so Y = tanh([-0.1*0.1+0.2*0.2, 1*0.1-2*0.2, -1*0.1+3*0.2]) = tanh([0.03, -0.3, 0.5])
    // Y_h for batch 0 = Y at time_step 0 = tanh([0.03, -0.3, 0.5])
    let y_h_batch0_f0: f32 = f32::tanh(0.03);
    let y_h_batch0_f1: f32 = f32::tanh(-0.3);
    let y_h_batch0_f2: f32 = f32::tanh(0.5);

    // batch 1 has sequence_lens=0 so Y_h must be zero (not initial_h).
    let y_h_dims: Vec<i64> = vec![num_directions, batch_size, hidden_size];
    let y_h_data: Vec<f32> = vec![y_h_batch0_f0, y_h_batch0_f1, y_h_batch0_f2, 0.0, 0.0, 0.0];
    test.add_output::<f32>(&dims(&y_h_dims), &y_h_data);
    test.run();
}
