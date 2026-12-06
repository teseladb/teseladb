// Origin: ff274d68258e5ae1bc80c1bdb057c2a621f5d922e4ce06428bdd90dc4de5b260
//! The original's tests of `test/providers/cpu/rnn/deep_cpu_lstm_op_test.cc`, translated (026 FR-117, FR-128): each
//! test keeps its name, opset, data and expected values; the names drop the original's prefix that names
//! it (D-170).
//! Out with their execution provider (they run only on another provider of the original):
//! TestLSTMForward_OpSet22_CUDA.

use crate::tests::support::{ORIGINAL_DEFAULT_OPSET, OpTester, dims};

/// The original's `DuplicateContainer`: the contents copied to the end, so the original values are duplicated.
fn duplicate_container<T: Copy>(container: &[T]) -> Vec<T> {
    container.repeat(2)
}

/// The arguments of the original's `RunLstmTest`, with its defaults in [`RunLstmTest::defaults`].
struct RunLstmTest<'a> {
    x_data: &'a [f32],
    w_data: &'a [f32],
    is_initializer_w: bool,
    r_data: &'a [f32],
    is_initializer_r: bool,
    y_data: &'a [f32],
    y_h_data: &'a [f32],
    y_c_data: &'a [f32],
    input_size: i64,
    batch_size: i64,
    hidden_size: i64,
    seq_length: i64,
    b_data: Option<&'a [f32]>,
    p_data: Option<&'a [f32]>,
    initial_h_data: Option<&'a [f32]>,
    initial_c_data: Option<&'a [f32]>,
    sequence_lengths: Option<&'a [i32]>,
    direction: &'a str,
    clip: f32,
    output_sequence: bool,
    input_forget: bool,
    activations: Vec<&'a str>,
    activation_alphas: Vec<f32>,
    activation_betas: Vec<f32>,
    has_clip: bool,
}

impl RunLstmTest<'_> {
    /// The original's defaults; the data and sizes, which it requires, empty.
    fn defaults() -> RunLstmTest<'static> {
        RunLstmTest {
            x_data: &[],
            w_data: &[],
            is_initializer_w: false,
            r_data: &[],
            is_initializer_r: false,
            y_data: &[],
            y_h_data: &[],
            y_c_data: &[],
            input_size: 0,
            batch_size: 0,
            hidden_size: 0,
            seq_length: 0,
            b_data: None,
            p_data: None,
            initial_h_data: None,
            initial_c_data: None,
            sequence_lengths: None,
            direction: "forward",
            clip: 9999.0,
            output_sequence: true,
            input_forget: false,
            activations: Vec::new(),
            activation_alphas: Vec::new(),
            activation_betas: Vec::new(),
            has_clip: true,
        }
    }

    /// The original's `RunLstmTest`.
    fn run(&self) {
        let mut test = OpTester::with_opset("LSTM", ORIGINAL_DEFAULT_OPSET);

        let num_directions: i64 = if self.direction == "bidirectional" { 2 } else { 1 };

        let mut activations = self.activations.clone();
        if activations.is_empty() {
            activations = vec!["sigmoid", "tanh", "tanh"];
        }
        if num_directions == 2 && activations.len() == 3 {
            activations = duplicate_container(&activations);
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
        test.add_attribute_int("input_forget", i64::from(self.input_forget));
        if self.has_clip {
            test.add_attribute_float("clip", self.clip);
        }

        let (seq_length, batch_size, input_size, hidden_size) =
            (self.seq_length, self.batch_size, self.input_size, self.hidden_size);
        test.add_input::<f32>(&dims(&[seq_length, batch_size, input_size]), self.x_data);
        test.add_input_initializer::<f32>(
            &dims(&[num_directions, 4 * hidden_size, input_size]),
            self.w_data,
            self.is_initializer_w,
        );
        test.add_input_initializer::<f32>(
            &dims(&[num_directions, 4 * hidden_size, hidden_size]),
            self.r_data,
            self.is_initializer_r,
        );

        match self.b_data {
            Some(b_data) => {
                test.add_input::<f32>(&dims(&[num_directions, 8 * hidden_size]), b_data)
            }
            None => test.add_optional_input_edge::<f32>(),
        };
        match self.sequence_lengths {
            Some(sequence_lengths) => test.add_input::<i32>(&dims(&[batch_size]), sequence_lengths),
            None => test.add_optional_input_edge::<i32>(),
        };
        let state_dims = dims(&[num_directions, batch_size, hidden_size]);
        match self.initial_h_data.filter(|d| !d.is_empty()) {
            Some(initial_h_data) => test.add_input::<f32>(&state_dims, initial_h_data),
            None => test.add_optional_input_edge::<f32>(),
        };
        match self.initial_c_data.filter(|d| !d.is_empty()) {
            Some(initial_c_data) => test.add_input::<f32>(&state_dims, initial_c_data),
            None => test.add_optional_input_edge::<f32>(),
        };
        match self.p_data.filter(|d| !d.is_empty()) {
            Some(p_data) => {
                test.add_input::<f32>(&dims(&[num_directions, 3 * hidden_size]), p_data)
            }
            None => test.add_optional_input_edge::<f32>(),
        };

        if self.output_sequence && !self.y_data.is_empty() {
            test.add_output::<f32>(
                &dims(&[seq_length, num_directions, batch_size, hidden_size]),
                self.y_data,
            );
        } else {
            // add placeholder so node counts match as Y_h will always be the second Y_data,
            // so Y must exist as the first Y_data
            test.add_optional_output_edge::<f32>();
        }
        if !self.y_h_data.is_empty() {
            test.add_output::<f32>(&state_dims, self.y_h_data);
        } else {
            test.add_optional_output_edge::<f32>();
        }
        if !self.y_c_data.is_empty() {
            test.add_output::<f32>(&state_dims, self.y_c_data);
        } else {
            test.add_optional_output_edge::<f32>();
        }

        test.set_output_abs_err(0.0001);
        test.run();
    }
}

/// The original's `SimpleWeightsNoBiasTwoRows`.
fn simple_weights_no_bias_two_rows(
    direction: &str,
    y_data: &[f32],
    y_h_data: &[f32],
    y_c_data: &[f32],
    seq_lengths: Option<&[i32]>,
) {
    let seq_length: i64 = 2;
    let batch_size: i64 = 2;
    let input_size: i64 = 1;
    let hidden_size: i64 = 3;

    let num_directions: i64 = if direction == "bidirectional" { 2 } else { 1 };

    let x_data: Vec<f32> = vec![1.0, 2.0, 10.0, 11.0];

    let mut w_data: Vec<f32> = vec![0.1, 0.2, 0.3, 0.4, 1.0, 2.0, 3.0, 4.0, 10.0, 11.0, 12.0, 13.0];

    let r_data: Vec<f32> = vec![0.1; (num_directions * 4 * hidden_size * hidden_size) as usize];

    // duplicate for bidirectional
    if num_directions == 2 {
        w_data = duplicate_container(&w_data);
    }

    let mut args = RunLstmTest {
        x_data: &x_data,
        w_data: &w_data,
        r_data: &r_data,
        y_data,
        y_h_data,
        y_c_data,
        input_size,
        batch_size,
        hidden_size,
        seq_length,
        sequence_lengths: seq_lengths,
        direction,
        ..RunLstmTest::defaults()
    };
    args.run();

    // need at least one output, so we need Y_h or Y_c to be requested (non-empty output to compare against) in order
    // to test Y not being returned (output_sequence == false)
    if !y_h_data.is_empty() || !y_c_data.is_empty() {
        args.clip = 999.0;
        args.output_sequence = false;
        args.run();
    }
}

// LSTMTest.RejectsUnrepresentableOutputStrideBeforeAllocation (fix between 1.29.0 and 1.31.1, 026 T338): a
// zero-length sequence keeps the input and the expected output empty even for a batch this large.
#[test]
fn rejects_unrepresentable_output_stride_before_allocation() {
    let batch_size = (i32::MAX / 2 + 1) as usize;
    for direction in ["forward", "reverse", "bidirectional"] {
        for hidden_size in [1usize, 2, 4] {
            if direction != "bidirectional" && hidden_size == 1 {
                continue;
            }
            let num_directions = if direction == "bidirectional" { 2 } else { 1 };
            let gates = 4 * hidden_size;
            let mut test = OpTester::with_opset("LSTM", ORIGINAL_DEFAULT_OPSET);
            test.add_attribute_string("direction", direction);
            test.add_attribute_int("hidden_size", hidden_size as i64);
            test.add_input::<f32>(&[0, batch_size, 1], &[]);
            test.add_input::<f32>(&[num_directions, gates, 1], &vec![0.0; num_directions * gates]);
            test.add_input::<f32>(
                &[num_directions, gates, hidden_size],
                &vec![0.0; num_directions * gates * hidden_size],
            );
            test.add_output::<f32>(&[0, num_directions, batch_size, hidden_size], &[]);
            test.add_optional_output_edge::<f32>();
            test.add_optional_output_edge::<f32>();
            test.run_expect_failure("LSTM output stride exceeds the maximum supported int value");
        }
    }
}

// LSTMTest.ForwardSimpleWeightsNoBiasTwoRows
#[test]
fn forward_simple_weights_no_bias_two_rows() {
    let y_data: Vec<f32> = vec![
        0.28828835, 0.36581863, 0.45679406, 0.34526032, 0.4722086, 0.5585091, 0.84196719,
        0.89402526, 0.9107305, 0.8588283, 0.9070378, 0.92382453,
    ];

    let y_h_data: Vec<f32> =
        vec![0.84196719, 0.89402526, 0.9107305, 0.8588283, 0.9070378, 0.92382453];

    let y_c_data: Vec<f32> = vec![1.2773114, 1.4418104, 1.5317904, 1.3249796, 1.5106311, 1.6145154];

    simple_weights_no_bias_two_rows("forward", &y_data, &y_h_data, &y_c_data, None);

    // test Y_h and Y_c being optional
    simple_weights_no_bias_two_rows("forward", &y_data, &[], &[], None);
}

// LSTMTest.ReverseSimpleWeightsNoBiasTwoRows
#[test]
fn reverse_simple_weights_no_bias_two_rows() {
    let y_data: Vec<f32> = vec![
        0.55391603, 0.69201493, 0.8269602, 0.6404641, 0.82303363, 0.9161071, 0.61249432,
        0.70678632, 0.7409462, 0.6275989, 0.71640738, 0.74624585,
    ];

    let y_h_data: Vec<f32> =
        vec![0.55391603, 0.69201493, 0.8269602, 0.6404641, 0.82303363, 0.9161071];

    let y_c_data: Vec<f32> = vec![1.2785056, 1.4679949, 1.5764126, 1.3496083, 1.5477229, 1.6563306];

    simple_weights_no_bias_two_rows("reverse", &y_data, &y_h_data, &y_c_data, None);
}

// LSTMTest.BidirectionalSimpleWeightsNoBiasTwoRows
#[test]
fn bidirectional_simple_weights_no_bias_two_rows() {
    let y_data: Vec<f32> = vec![
        0.28828835, 0.36581863, 0.45679406, 0.34526032, 0.4722086, 0.5585091, 0.55391603,
        0.69201493, 0.8269602, 0.6404641, 0.82303363, 0.9161071, 0.84196719, 0.89402526, 0.9107305,
        0.8588283, 0.9070378, 0.92382453, 0.61249432, 0.70678632, 0.7409462, 0.6275989, 0.71640738,
        0.74624585,
    ];

    let y_h_data: Vec<f32> = vec![
        // we did the forward processing of X_data[1] last
        0.84196719, 0.89402526, 0.9107305, 0.8588283, 0.9070378, 0.92382453,
        // and the reverse processing of X_data[0] last as the X_data order was reversed
        0.55391603, 0.69201493, 0.8269602, 0.6404641, 0.82303363, 0.9161071,
    ];

    let y_c_data: Vec<f32> = vec![
        1.2773114, 1.4418104, 1.5317904, 1.3249796, 1.5106311, 1.6145154, 1.2785056, 1.4679949,
        1.5764126, 1.3496083, 1.5477229, 1.6563306,
    ];

    // cudnn don't support customized activation
    simple_weights_no_bias_two_rows("bidirectional", &y_data, &y_h_data, &y_c_data, None);
}

// LSTMTest.MixedSequenceLengths
#[test]
fn mixed_sequence_lengths() {
    // we don't have numpy output for this, but by testing twice and swapping which batch is smaller
    // we can largely verify the behavior by comparing to ForwardSimpleWeightsNoBiasTwoRows output.
    let seq_lengths: Vec<i32> = vec![1, 2];

    let y_data: Vec<f32> = vec![
        0.28828835, 0.36581863, 0.45679406, 0.34526032, 0.4722086, 0.5585091, 0.0, 0.0, 0.0,
        0.8588283, 0.9070378, 0.92382453,
    ];

    let y_h_data: Vec<f32> =
        vec![0.28828835, 0.36581863, 0.45679406, 0.8588283, 0.9070378, 0.92382453];

    let y_c_data: Vec<f32> = vec![
        0.5249794, 0.54983425,
        0.5744428, // see intermediate output from ForwardSimpleWeightsNoBiasTwoRows
        1.3249796, 1.5106311, 1.6145154,
    ];

    // Not able to mask on Y_c for CUDA using cudnn lib
    simple_weights_no_bias_two_rows("forward", &y_data, &y_h_data, &y_c_data, Some(&seq_lengths));

    // swap which one is short
    let seq_lengths: Vec<i32> = vec![2, 1];

    let y_data: Vec<f32> = vec![
        0.28828835, 0.36581863, 0.45679406, 0.34526032, 0.4722086, 0.5585091, 0.84196719,
        0.89402526, 0.9107305, 0.0, 0.0, 0.0,
    ];

    let y_h_data: Vec<f32> =
        vec![0.84196719, 0.89402526, 0.9107305, 0.34526032, 0.4722086, 0.5585091];

    let y_c_data: Vec<f32> =
        vec![1.2773114, 1.4418104, 1.5317904, 0.54983425, 0.59868795, 0.6456566];

    simple_weights_no_bias_two_rows("forward", &y_data, &y_h_data, &y_c_data, Some(&seq_lengths));
}

// LSTMTest.MixedSequenceLengthsReverse
#[test]
fn mixed_sequence_lengths_reverse() {
    // we don't have numpy output for this, but by testing twice and swapping which batch is smaller
    // we can largely verify the behavior by comparing to ReverseSimpleWeightsNoBiasTwoRows output.
    let seq_lengths: Vec<i32> = vec![1, 2];

    let y_data: Vec<f32> = vec![
        0.28828844, 0.36581877, 0.45679423, 0.6404641, 0.82303363, 0.9161071, 0.0, 0.0, 0.0,
        0.6275989, 0.71640738, 0.74624585,
    ];

    let y_h_data: Vec<f32> =
        vec![0.28828844, 0.36581877, 0.45679423, 0.6404641, 0.82303363, 0.9161071];

    let y_c_data: Vec<f32> =
        vec![0.5249794, 0.54983425, 0.5744428, 1.3496083, 1.5477229, 1.6563306];

    simple_weights_no_bias_two_rows("reverse", &y_data, &y_h_data, &y_c_data, Some(&seq_lengths));

    // swap which one is short
    let seq_lengths: Vec<i32> = vec![2, 1];

    let y_data: Vec<f32> = vec![
        0.55391603, 0.69201493, 0.8269602, 0.34526044, 0.47220877, 0.55850935, 0.61249432,
        0.70678632, 0.7409462, 0.0, 0.0, 0.0,
    ];

    let y_h_data: Vec<f32> =
        vec![0.55391603, 0.69201493, 0.8269602, 0.34526044, 0.47220877, 0.55850935];

    let y_c_data: Vec<f32> =
        vec![1.2785056, 1.4679949, 1.5764126, 0.54983425, 0.59868795, 0.6456566];

    simple_weights_no_bias_two_rows("reverse", &y_data, &y_h_data, &y_c_data, Some(&seq_lengths));
}

// test path in LSTM model where batch_parallel_ is false and there are multiple steps (seq_length > 1)
// LSTMTest.BatchParallelFalseSeqLengthGreaterThanOne
#[test]
fn batch_parallel_false_seq_length_greater_than_one() {
    let seq_length: i64 = 2;
    let batch_size: i64 = 1;
    let input_size: i64 = 1;
    let hidden_size: i64 = 2;

    let num_directions: i64 = 1;

    let x_data: Vec<f32> = vec![1.0, 2.0];

    let w_data: Vec<f32> = vec![0.1, 0.2, 0.3, 0.4, 1.0, 2.0, 3.0, 4.0];

    let r_data: Vec<f32> = vec![0.1; (num_directions * 4 * hidden_size * hidden_size) as usize];

    let y_data: Vec<f32> = vec![0.27546653, 0.29941525, 0.5090318, 0.57476457];

    let y_c_data: Vec<f32> = vec![1.0272107, 1.1525432];

    for is_initializer_w in [false, true] {
        for is_initializer_r in [false, true] {
            RunLstmTest {
                x_data: &x_data,
                w_data: &w_data,
                is_initializer_w,
                r_data: &r_data,
                is_initializer_r,
                y_data: &y_data,
                y_c_data: &y_c_data,
                input_size,
                batch_size,
                hidden_size,
                seq_length,
                ..RunLstmTest::defaults()
            }
            .run();
        }
    }
}

/// The original's `LargeBatchWithClip`: makes sure GateComputations works correctly if batch_parallel_ is true due
/// to large batch size.
fn run_large_batch_with_clip(y_h_data: &[f32], clip: f32) {
    let seq_length: i64 = 2;
    let batch_size: i64 = 32;
    let input_size: i64 = 1;
    let hidden_size: i64 = 3;

    let direction = "forward";
    let num_directions: i64 = 1;

    // generate input of 64 values
    let increment: f32 = 1.0;
    let mut i: f32 = 0.0;
    let x_data: Vec<f32> = (0..batch_size * seq_length)
        .map(|_| {
            i += increment;
            i
        })
        .collect();

    let w_data: Vec<f32> = vec![0.1, 0.2, 0.3, 0.4, 1.0, 2.0, 3.0, 4.0, 10.0, 11.0, 12.0, 13.0];

    let r_data: Vec<f32> = vec![0.1; (num_directions * 4 * hidden_size * hidden_size) as usize];

    for is_initializer_w in [false, true] {
        for is_initializer_r in [false, true] {
            RunLstmTest {
                x_data: &x_data,
                w_data: &w_data,
                is_initializer_w,
                r_data: &r_data,
                is_initializer_r,
                y_h_data,
                input_size,
                batch_size,
                hidden_size,
                seq_length,
                direction,
                clip,
                ..RunLstmTest::defaults()
            }
            .run();
        }
    }
}

// LSTMTest.LargeBatchNoClipping
#[test]
fn large_batch_no_clipping() {
    let y_h_data: Vec<f32> = vec![
        0.903879, 0.9135572, 0.91772245, 0.90897038, 0.9213243, 0.92825467, 0.9136582, 0.92815113,
        0.936761, 0.91799162, 0.93406357, 0.9434456, 0.92199681, 0.9391206, 0.94859476, 0.9256936,
        0.9434019, 0.95250664, 0.9290996, 0.94699686, 0.95545127, 0.9322321, 0.94999634,
        0.95765468, 0.9351076, 0.9524867, 0.95929726, 0.9377427, 0.9545467, 0.9605189, 0.9401536,
        0.956246, 0.9614262, 0.94235605, 0.957645, 0.9620994, 0.9443654, 0.95879495, 0.9625986,
        0.9461964, 0.9597392, 0.9629687, 0.947863, 0.96051397, 0.963243, 0.94937864, 0.9611493,
        0.9634463, 0.9507559, 0.96167006, 0.96359692, 0.95200645, 0.9620968, 0.9637085, 0.95314133,
        0.9624464, 0.9637912, 0.9541707, 0.9627328, 0.96385246, 0.95510395, 0.96296733, 0.9638978,
        0.9559497, 0.96315942, 0.96393147, 0.95671607, 0.96331673, 0.96395638, 0.9574102,
        0.96344554, 0.96397483, 0.9580388, 0.96355102, 0.9639885, 0.958608, 0.9636374, 0.9639986,
        0.9591232, 0.9637081, 0.9640061, 0.9595896, 0.96376601, 0.96401169, 0.9600118, 0.9638134,
        0.9640158, 0.96039386, 0.9638522, 0.9640189, 0.9607396, 0.963884, 0.96402112, 0.96105254,
        0.96391004, 0.9640228,
    ];

    run_large_batch_with_clip(&y_h_data, 9999.0);
}

// make sure GateComputations with clipping works correctly if batch_parallel_ is true due to large batch size
// LSTMTest.LargeBatchWithClip
#[test]
fn large_batch_with_clip() {
    let y_h_data: Vec<f32> = vec![
        0.88572926, 0.89251395, 0.89655037, 0.8907429, 0.9003569, 0.9072743, 0.89535827, 0.9072743,
        0.9159616, 0.89963124, 0.9132828, 0.9228067, 0.903582, 0.9184351, 0.92809163, 0.90723279,
        0.9228067, 0.93211437, 0.91038955, 0.9264847, 0.93514718, 0.9132828, 0.9295586, 0.93741938,
        0.9159616, 0.93211437, 0.9391149, 0.9184351, 0.9342311, 0.9403769, 0.9207132, 0.9359791,
        0.94131462, 0.9228067, 0.93741938, 0.9420107, 0.9247268, 0.9386042, 0.9425271, 0.9264847,
        0.9395777, 0.94266769, 0.92809163, 0.9403769, 0.94266769, 0.9295586, 0.94103248,
        0.94266769, 0.9308961, 0.94157007, 0.94266769, 0.93211437, 0.9420107, 0.94266769, 0.933223,
        0.94237184, 0.94266769, 0.9342311, 0.94266769, 0.94266769, 0.93514718, 0.94266769,
        0.94266769, 0.9359791, 0.94266769, 0.94266769, 0.93673424, 0.94266769, 0.94266769,
        0.93741938, 0.94266769, 0.94266769, 0.9380408, 0.94266769, 0.94266769, 0.9386042,
        0.94266769, 0.94266769, 0.9391149, 0.94266769, 0.94266769, 0.9395777, 0.94266769,
        0.94266769, 0.939997, 0.94266769, 0.94266769, 0.9403769, 0.94266769, 0.94266769, 0.9407209,
        0.94266769, 0.94266769, 0.94103248, 0.94266769, 0.94266769,
    ];

    run_large_batch_with_clip(&y_h_data, 4.0);
}

// The original's legacy tests

/// The arguments of the original's `LstmOpContext2x1x2x2::RunTest`, with its defaults in [`LstmCase::defaults`].
struct LstmCase<'a> {
    x: &'a [f32],
    batch_size: i64,
    seq_length: i64,
    initial_h: Option<&'a [f32]>,
    initial_c: Option<&'a [f32]>,
    expected_y: &'a [f32],
    expected_y_h: &'a [f32],
    expected_y_c: &'a [f32],
    sequence_lens: Option<&'a [i32]>,
    use_bias: bool,
    use_peepholes: bool,
    clip: f32,
    input_forget: bool,
    has_clip: bool,
}

impl LstmCase<'_> {
    /// The original's defaults; the input, sizes and expected `Y`, which it requires, empty.
    fn defaults() -> LstmCase<'static> {
        LstmCase {
            x: &[],
            batch_size: 0,
            seq_length: 0,
            initial_h: None,
            initial_c: None,
            expected_y: &[],
            expected_y_h: &[],
            expected_y_c: &[],
            sequence_lens: None,
            use_bias: true,
            use_peepholes: true,
            clip: 9999.0,
            input_forget: false,
            has_clip: true,
        }
    }
}

/// The original's `LstmOpContext2x1x2x2`: the weights of an LSTM of input size 2 and hidden size 2, in one or both
/// directions.
struct LstmOpContext2x1x2x2 {
    direction: &'static str,
    activation_func_names: Vec<&'static str>,
    activation_alphas: Vec<f32>,
    activation_betas: Vec<f32>,
    input_weights: Vec<f32>,
    recurrent_weights: Vec<f32>,
    bias: Vec<f32>,
    peephole_weights: Vec<f32>,
}

impl LstmOpContext2x1x2x2 {
    const INPUT_SIZE: i64 = 2;
    const HIDDEN_SIZE: i64 = 2;

    /// The original's constructor with no activations, alphas or betas.
    fn new(direction: &'static str) -> LstmOpContext2x1x2x2 {
        LstmOpContext2x1x2x2::with(direction, &[], &[], &[])
    }

    /// The original's constructor.
    fn with(
        direction: &'static str,
        activations: &[&'static str],
        activation_alphas: &[f32],
        activation_betas: &[f32],
    ) -> LstmOpContext2x1x2x2 {
        let num_directions = if direction == "bidirectional" { 2 } else { 1 };
        // W[iofc] (4*hidden, X_data)
        let input_weights: Vec<f32> = vec![
            -0.494659, 0.0453352, -0.487793, 0.417264, //
            -0.0175329, 0.489074, -0.446013, 0.414029, //
            -0.0091708, -0.255364, -0.106952, -0.266717, //
            -0.0888852, -0.428709, -0.283349, 0.208792,
        ];
        // R[iofc] (4*hidden, hidden)
        let recurrent_weights: Vec<f32> = vec![
            0.146626, -0.0620289, -0.0815302, 0.100482, //
            -0.219535, -0.306635, -0.28515, -0.314112, //
            -0.228172, 0.405972, 0.31576, 0.281487, //
            -0.394864, 0.42111, -0.386624, -0.390225,
        ];
        // P[iof] (3*hidden)
        let peephole_weights: Vec<f32> =
            vec![0.2345, 5235.0 / 10000.0, 0.4378, 0.3475, 0.8927, 0.3456];
        // Wb[iofc], Rb[iofc] (8*hidden)
        let bias: Vec<f32> = vec![
            // Wb[iofc]
            0.381619, 0.0323954, -0.14449, 0.420804, -0.258721, 0.45056, -0.250755, 0.0967895,
            // Rb[iofc]
            0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
        ];
        LstmOpContext2x1x2x2 {
            direction,
            activation_func_names: activations.to_vec(),
            activation_alphas: activation_alphas.to_vec(),
            activation_betas: activation_betas.to_vec(),
            input_weights: input_weights.repeat(num_directions),
            recurrent_weights: recurrent_weights.repeat(num_directions),
            bias: bias.repeat(num_directions),
            peephole_weights: peephole_weights.repeat(num_directions),
        }
    }

    /// The original's `RunTest`: runs with and without output_sequence to test UniDirectionalLstm handling when Y
    /// isn't returned.
    fn run_test(&self, case: &LstmCase<'_>) {
        for output_sequence in [false, true] {
            RunLstmTest {
                x_data: case.x,
                w_data: &self.input_weights,
                is_initializer_w: false,
                r_data: &self.recurrent_weights,
                is_initializer_r: false,
                y_data: case.expected_y,
                y_h_data: case.expected_y_h,
                y_c_data: case.expected_y_c,
                input_size: Self::INPUT_SIZE,
                batch_size: case.batch_size,
                hidden_size: Self::HIDDEN_SIZE,
                seq_length: case.seq_length,
                b_data: if case.use_bias { Some(&self.bias) } else { None },
                p_data: if case.use_peepholes { Some(&self.peephole_weights) } else { None },
                initial_h_data: case.initial_h,
                initial_c_data: case.initial_c,
                sequence_lengths: case.sequence_lens,
                direction: self.direction,
                clip: case.clip,
                output_sequence,
                input_forget: case.input_forget,
                activations: self.activation_func_names.clone(),
                activation_alphas: self.activation_alphas.clone(),
                activation_betas: self.activation_betas.clone(),
                has_clip: case.has_clip,
            }
            .run();
        }
    }
}

// LSTMTest.TestLSTMForwardPeepHole
#[test]
fn test_lstm_forward_peep_hole() {
    ///////////////Attributes////////////////////////
    let seq_len: i64 = 2;
    let batch_size: i64 = 1;

    let input: Vec<f32> = vec![-0.455351, -0.276391, -0.185934, -0.269585];
    let y_data: Vec<f32> = vec![-0.025106248, 0.05612617, -0.03277518, 0.05935364];
    let y_h_data: Vec<f32> = vec![-0.03277518, 0.05935364];
    let y_c_data: Vec<f32> = vec![-0.0780206, 0.098829];

    // Run Test
    let context = LstmOpContext2x1x2x2::new("forward");
    context.run_test(&LstmCase {
        x: &input,
        batch_size,
        seq_length: seq_len,
        initial_h: None,
        initial_c: None,
        expected_y: &y_data,
        expected_y_h: &y_h_data,
        expected_y_c: &y_c_data,
        ..LstmCase::defaults()
    });
}

// LSTMTest.TestLSTMBidirectionalBasic
#[test]
fn test_lstm_bidirectional_basic() {
    let seq_len: i64 = 2;
    let batch_size: i64 = 1;

    let x_data: Vec<f32> = vec![-0.455351, -0.276391, -0.185934, -0.269585];
    let y_data: Vec<f32> = vec![
        -0.0251062, 0.0561262, -0.0318928, 0.0762679, -0.0327752, 0.0593536, -0.0306872, 0.028035,
    ];
    let y_h_data: Vec<f32> = vec![-0.0327752, 0.0593536, -0.0318928, 0.0762679];
    let y_c_data: Vec<f32> = vec![-0.0780206, 0.098829, -0.0753684, 0.120794];

    let context = LstmOpContext2x1x2x2::new("bidirectional");
    context.run_test(&LstmCase {
        x: &x_data,
        batch_size,
        seq_length: seq_len,
        initial_h: None,
        initial_c: None,
        expected_y: &y_data,
        expected_y_h: &y_h_data,
        expected_y_c: &y_c_data,
        ..LstmCase::defaults()
    });
}

// LSTMTest.TestLSTMForwardNoBiasUsePeepholes
#[test]
fn test_lstm_forward_no_bias_use_peepholes() {
    let seq_len: i64 = 2;
    let batch_size: i64 = 1;

    let use_bias: bool = false;
    let use_peepholes: bool = true;
    let x_data: Vec<f32> = vec![-0.455351, -0.276391, -0.185934, -0.269585];

    let y_data: Vec<f32> = vec![0.04154162, 0.01969122, 0.05298181, 0.0030589];
    let y_h_data: Vec<f32> = vec![0.05298181, 0.0030589];
    let y_c_data: Vec<f32> = vec![0.11169686, 0.00625722];

    let context = LstmOpContext2x1x2x2::new("forward");
    context.run_test(&LstmCase {
        x: &x_data,
        batch_size,
        seq_length: seq_len,
        initial_h: None,
        initial_c: None,
        expected_y: &y_data,
        expected_y_h: &y_h_data,
        expected_y_c: &y_c_data,
        sequence_lens: None,
        use_bias,
        use_peepholes,
        ..LstmCase::defaults()
    });
}

// LSTMTest.TestLSTMForwardInputForget
#[test]
fn test_lstm_forward_input_forget() {
    let seq_len: i64 = 2;
    let batch_size: i64 = 1;

    let use_bias: bool = true;
    let use_peepholes: bool = true;
    let input_forget: bool = true;
    let clip: f32 = 999.0;

    let x_data: Vec<f32> = vec![-0.455351, -0.276391, -0.185934, -0.269585];

    let y_data: Vec<f32> = vec![-0.02510626, 0.05612619, -0.0314321, 0.05087372];
    let y_h_data: Vec<f32> = vec![-0.0314321, 0.05087372];
    let y_c_data: Vec<f32> = vec![-0.07474898, 0.08480116];

    let context = LstmOpContext2x1x2x2::new("forward");
    // cudnn don't support peepholes
    context.run_test(&LstmCase {
        x: &x_data,
        batch_size,
        seq_length: seq_len,
        initial_h: None,
        initial_c: None,
        expected_y: &y_data,
        expected_y_h: &y_h_data,
        expected_y_c: &y_c_data,
        sequence_lens: None,
        use_bias,
        use_peepholes,
        clip,
        input_forget,
        ..LstmCase::defaults()
    });
}

// LSTMTest.TestLSTMForwardClip
#[test]
fn test_lstm_forward_clip() {
    let seq_len: i64 = 2;
    let batch_size: i64 = 1;

    let use_bias: bool = true;
    let use_peepholes: bool = true;
    let clip: f32 = 0.1;

    let x_data: Vec<f32> = vec![-0.455351, -0.276391, -0.185934, -0.269585];

    let y_data: Vec<f32> = vec![-0.02280854, 0.02744377, -0.03516197, 0.03875681];
    let y_h_data: Vec<f32> = vec![-0.03516197, 0.03875681];
    let y_c_data: Vec<f32> = vec![-0.07415761, 0.07395997];

    let context = LstmOpContext2x1x2x2::new("forward");
    context.run_test(&LstmCase {
        x: &x_data,
        batch_size,
        seq_length: seq_len,
        initial_h: None,
        initial_c: None,
        expected_y: &y_data,
        expected_y_h: &y_h_data,
        expected_y_c: &y_c_data,
        sequence_lens: None,
        use_bias,
        use_peepholes,
        clip,
        ..LstmCase::defaults()
    });
}

// LSTMTest.TestLSTMBackward
#[test]
fn test_lstm_backward() {
    let seq_len: i64 = 2;
    let batch_size: i64 = 1;

    let x_data: Vec<f32> = vec![-0.455351, -0.276391, -0.185934, -0.269585];

    let y_data: Vec<f32> = vec![-0.03189282, 0.07626793, -0.03068724, 0.02803503];
    let y_h_data: Vec<f32> = vec![-0.03189282, 0.07626793];
    let y_c_data: Vec<f32> = vec![-0.07536839, 0.12079399];

    let context = LstmOpContext2x1x2x2::new("reverse");
    context.run_test(&LstmCase {
        x: &x_data,
        batch_size,
        seq_length: seq_len,
        initial_h: None,
        initial_c: None,
        expected_y: &y_data,
        expected_y_h: &y_h_data,
        expected_y_c: &y_c_data,
        ..LstmCase::defaults()
    });
}

// LSTMTest.TestLSTMBackward_gpu
#[test]
fn test_lstm_backward_gpu() {
    let seq_len: i64 = 2;
    let batch_size: i64 = 1;

    let x_data: Vec<f32> = vec![-0.455351, -0.276391, -0.185934, -0.269585];

    let y_data: Vec<f32> = vec![-0.033075746, 0.07445574, -0.031248707, 0.027853041];
    let y_h_data: Vec<f32> = vec![-0.033075746, 0.07445574];
    let y_c_data: Vec<f32> = vec![-0.07669979, 0.11975205];

    let context = LstmOpContext2x1x2x2::new("reverse");
    // Disable peephole since cudnn doesn't support it
    context.run_test(&LstmCase {
        x: &x_data,
        batch_size,
        seq_length: seq_len,
        initial_h: None,
        initial_c: None,
        expected_y: &y_data,
        expected_y_h: &y_h_data,
        expected_y_c: &y_c_data,
        sequence_lens: None,
        use_bias: true,
        use_peepholes: false,
        ..LstmCase::defaults()
    });
}

// LSTMTest.TestLSTMForwardHiddenState
#[test]
fn test_lstm_forward_hidden_state() {
    let seq_len: i64 = 2;
    let batch_size: i64 = 1;

    let use_bias: bool = true;
    let use_peepholes: bool = false;

    let x_data: Vec<f32> = vec![-0.455351, -0.276391, -0.185934, -0.269585];
    let hidden_state: Vec<f32> = vec![0.34, 0.72];

    let y_data: Vec<f32> = vec![0.01797521, -0.07104912, -0.03174796, -0.0152949];
    let y_h_data: Vec<f32> = vec![-0.03174796, -0.0152949];
    let y_c_data: Vec<f32> = vec![-0.07285583, -0.02545788];

    let context = LstmOpContext2x1x2x2::new("forward");
    context.run_test(&LstmCase {
        x: &x_data,
        batch_size,
        seq_length: seq_len,
        initial_h: Some(&hidden_state),
        initial_c: None,
        expected_y: &y_data,
        expected_y_h: &y_h_data,
        expected_y_c: &y_c_data,
        sequence_lens: None,
        use_bias,
        use_peepholes,
        ..LstmCase::defaults()
    });
}

// LSTMTest.TestLSTMForwardCellState
#[test]
fn test_lstm_forward_cell_state() {
    let seq_len: i64 = 2;
    let batch_size: i64 = 1;

    let use_bias: bool = true;
    let use_peepholes: bool = false;

    let x_data: Vec<f32> = vec![-0.455351, -0.276391, -0.185934, -0.269585];
    let hidden_state: Vec<f32> = vec![0.34, 0.72];
    let cell_state: Vec<f32> = vec![0.63, 0.21];

    let y_data: Vec<f32> = vec![0.12797015, 0.0097284, 0.02716939, 0.01842997];
    let y_h_data: Vec<f32> = vec![0.02716939, 0.01842997];
    let y_c_data: Vec<f32> = vec![0.06408449, 0.03139432];

    let context = LstmOpContext2x1x2x2::new("forward");
    context.run_test(&LstmCase {
        x: &x_data,
        batch_size,
        seq_length: seq_len,
        initial_h: Some(&hidden_state),
        initial_c: Some(&cell_state),
        expected_y: &y_data,
        expected_y_h: &y_h_data,
        expected_y_c: &y_c_data,
        sequence_lens: None,
        use_bias,
        use_peepholes,
        ..LstmCase::defaults()
    });
}

// LSTMTest.TestLSTMActivation
#[test]
fn test_lstm_activation() {
    let seq_len: i64 = 2;
    let batch_size: i64 = 1;

    let activations: Vec<&str> = vec!["tanh", "sigmoid", "tanh"];

    let use_bias: bool = true;
    let use_peepholes: bool = false;

    let x_data: Vec<f32> = vec![-0.455351, -0.276391, -0.185934, -0.269585];

    let y_data: Vec<f32> = vec![-0.0660155, 0.0351227, -0.04236888, 0.0177365];
    let y_h_data: Vec<f32> = vec![-0.04236888, 0.0177365];
    let y_c_data: Vec<f32> = vec![0.1624992, 0.04672481];

    let context = LstmOpContext2x1x2x2::with("forward", &activations, &[], &[]);
    context.run_test(&LstmCase {
        x: &x_data,
        batch_size,
        seq_length: seq_len,
        initial_h: None,
        initial_c: None,
        expected_y: &y_data,
        expected_y_h: &y_h_data,
        expected_y_c: &y_c_data,
        sequence_lens: None,
        use_bias,
        use_peepholes,
        ..LstmCase::defaults()
    });
}

// Original comments:
//   test correctness for batch size > 1 and
//   memory reallocation due to change in batch size
// The reallocation doesn't apply any more so this mainly tests larger batches with non-default activations.
// LSTMTest.TestLSTMBatchReallocation
#[test]
fn test_lstm_batch_reallocation() {
    ///////////////Attributes////////////////////////
    let seq_len: i64 = 2;
    let batch_size: i64 = 1;
    let use_bias: bool = true;
    let use_peepholes: bool = false;

    let activations: Vec<&str> = vec!["tanh", "sigmoid", "tanh"];

    //////////////////Inputs///////////////////////////////////
    let direction = "forward";

    let x_data: Vec<f32> = vec![-0.455351, -0.276391, -0.185934, -0.269585];
    let y_data: Vec<f32> = vec![-0.0660155, 0.0351227, -0.04236888, 0.0177365];
    let y_h_data: Vec<f32> = vec![-0.04236888, 0.0177365];
    let y_c_data: Vec<f32> = vec![0.1624992, 0.04672481];

    let context = LstmOpContext2x1x2x2::with(direction, &activations, &[], &[]);
    context.run_test(&LstmCase {
        x: &x_data,
        batch_size,
        seq_length: seq_len,
        initial_h: None,
        initial_c: None,
        expected_y: &y_data,
        expected_y_h: &y_h_data,
        expected_y_c: &y_c_data,
        sequence_lens: None,
        use_bias,
        use_peepholes,
        ..LstmCase::defaults()
    });

    let batch_size: i64 = 3;

    // updated from the original's test so that it's not the same 2 values repeated 6 times each which potentially hides issues
    let x_data: Vec<f32> = vec![
        -0.455351, -0.476391, -0.555351, -0.376391, -0.655351, -0.276391, -0.185934, -0.869585,
        -0.285934, -0.769585, -0.385934, -0.669585,
    ];

    /* numpy */
    let y_data: Vec<f32> = vec![
        -0.090715, 0.011908, -0.083193, 0.037192, -0.073643, 0.068889, -0.10545, -0.01573,
        -0.10621, -0.0056667, -0.10559, 0.015734,
    ];

    let y_h_data: Vec<f32> = vec![-0.10545, -0.01573, -0.10621, -0.0056667, -0.10559, 0.015734];

    let y_c_data: Vec<f32> = vec![0.21381, -0.096022, 0.23038, -0.0239, 0.24572, 0.051626];

    context.run_test(&LstmCase {
        x: &x_data,
        batch_size,
        seq_length: seq_len,
        initial_h: None,
        initial_c: None,
        expected_y: &y_data,
        expected_y_h: &y_h_data,
        expected_y_c: &y_c_data,
        sequence_lens: None,
        use_bias,
        use_peepholes,
        ..LstmCase::defaults()
    });
}

// Original comments:
//   test memory reallocation when sequence length increases
//   test correctness for batch size > 1 and
//   memory reallocation due to change in batch size
//   also tests the tricky Y_data write used to avoid copying data
// Most of these aren't relevant anymore as we don't re-use buffers given Compute is stateless.
// It does test a batch > 1 with bidirectional output and custom activations though.
// LSTMTest.TestLSTMOutputWrite
#[test]
fn test_lstm_output_write() {
    let seq_len: i64 = 2;
    let batch_size: i64 = 1;
    let activations: Vec<&str> = vec!["tanh", "sigmoid", "tanh", "tanh", "sigmoid", "tanh"];

    let use_bias: bool = true;
    let use_peepholes: bool = false;

    let x_data: Vec<f32> = vec![-0.455351, -0.276391, -0.185934, -0.269585];

    let y_data: Vec<f32> = vec![
        -0.06601551,
        0.03512269,
        -0.05520744,
        0.03879774,
        -0.04236888,
        0.01773649,
        -0.05332068,
        0.00207076,
    ];
    let y_h_data: Vec<f32> = vec![-0.04236888, 0.01773649, -0.05520744, 0.03879774];
    let y_c_data: Vec<f32> = vec![0.1624992, 0.04672481, 0.2200992, 0.08087098];

    let direction = "bidirectional";
    let context = LstmOpContext2x1x2x2::with(direction, &activations, &[], &[]);
    context.run_test(&LstmCase {
        x: &x_data,
        batch_size,
        seq_length: seq_len,
        initial_h: None,
        initial_c: None,
        expected_y: &y_data,
        expected_y_h: &y_h_data,
        expected_y_c: &y_c_data,
        sequence_lens: None,
        use_bias,
        use_peepholes,
        ..LstmCase::defaults()
    });

    let batch_size: i64 = 3;

    let x_data: Vec<f32> = vec![
        -0.455351, -0.776391, -0.355351, -0.576391, -0.255351, -0.376391, -0.185934, -0.169585,
        -0.285934, -0.469585, -0.385934, -0.669585,
    ];

    let y_data: Vec<f32> = vec![
        -0.1269719,
        -0.01049645,
        -0.09596697,
        -0.00592083,
        -0.06777587,
        -0.00001902,
        -0.12206709,
        -0.0051103,
        -0.08422903,
        -0.00768428,
        -0.05224226,
        -0.0042149,
        -0.02778835,
        0.00775075,
        -0.06541093,
        -0.00667958,
        -0.09953593,
        -0.00899231,
        -0.04350187,
        0.01127771,
        -0.07949658,
        -0.00425178,
        -0.10883409,
        -0.00926061,
    ];

    let y_h_data: Vec<f32> = vec![
        -0.02778835,
        0.00775075,
        -0.06541093,
        -0.00667958,
        -0.09953593,
        -0.00899231,
        -0.12206709,
        -0.0051103,
        -0.08422903,
        -0.00768428,
        -0.05224226,
        -0.0042149,
    ];

    let y_c_data: Vec<f32> = vec![
        0.14675268,
        0.01759163,
        0.19898503,
        -0.01828078,
        0.24029977,
        -0.02784352,
        0.265779,
        -0.01694398,
        0.22469461,
        -0.02200207,
        0.1828436,
        -0.01078442,
    ];

    context.run_test(&LstmCase {
        x: &x_data,
        batch_size,
        seq_length: seq_len,
        initial_h: None,
        initial_c: None,
        expected_y: &y_data,
        expected_y_h: &y_h_data,
        expected_y_c: &y_c_data,
        sequence_lens: None,
        use_bias,
        use_peepholes,
        ..LstmCase::defaults()
    });
}

// LSTMTest.TestLSTMSequenceLengthAllZeros
#[test]
fn test_lstm_sequence_length_all_zeros() {
    let seq_len: i64 = 2;
    let batch_size: i64 = 2;
    let activations: Vec<&str> = vec!["tanh", "sigmoid", "tanh", "tanh", "sigmoid", "tanh"];

    let use_bias: bool = true;
    let use_peepholes: bool = false;

    let x_data: Vec<f32> = vec![
        -0.455351, -0.776391, -0.355351, -0.576391, -0.185934, -0.169585, -0.285934, -0.469585,
    ];

    let sequence_length: Vec<i32> = vec![0, 0];

    let y_data: Vec<f32> =
        vec![0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];

    let y_h_data: Vec<f32> = vec![0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];

    let y_c_data: Vec<f32> = vec![0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];

    let direction = "bidirectional";
    let context = LstmOpContext2x1x2x2::with(direction, &activations, &[], &[]);
    context.run_test(&LstmCase {
        x: &x_data,
        batch_size,
        seq_length: seq_len,
        initial_h: None,
        initial_c: None,
        expected_y: &y_data,
        expected_y_h: &y_h_data,
        expected_y_c: &y_c_data,
        sequence_lens: Some(&sequence_length),
        use_bias,
        use_peepholes,
        ..LstmCase::defaults()
    });
}

// LSTMTest.TestLSTMSequenceLengthPartialZeros
#[test]
fn test_lstm_sequence_length_partial_zeros() {
    let seq_len: i64 = 2;
    let batch_size: i64 = 2;
    let activations: Vec<&str> = vec!["tanh", "sigmoid", "tanh", "tanh", "sigmoid", "tanh"];

    let use_bias: bool = true;
    let use_peepholes: bool = false;

    let x_data: Vec<f32> = vec![-0.455351, -0.776391, 0.0, 0.0, -0.185934, -0.169585, 0.0, 0.0];

    let sequence_length: Vec<i32> = vec![2, 0];

    let y_data: Vec<f32> = vec![
        -0.1269719,
        -0.01049645,
        0.0,
        0.0,
        -0.12206709,
        -0.0051103,
        0.0,
        0.0,
        -0.02778835,
        0.00775075,
        0.0,
        0.0,
        -0.04350187,
        0.01127771,
        0.0,
        0.0,
    ];

    let y_h_data: Vec<f32> =
        vec![-0.02778835, 0.00775075, 0.0, 0.0, -0.12206709, -0.0051103, 0.0, 0.0];

    let y_c_data: Vec<f32> =
        vec![0.14675268, 0.01759163, 0.0, 0.0, 0.265779, -0.01694398, 0.0, 0.0];

    let direction = "bidirectional";
    let context = LstmOpContext2x1x2x2::with(direction, &activations, &[], &[]);
    context.run_test(&LstmCase {
        x: &x_data,
        batch_size,
        seq_length: seq_len,
        initial_h: None,
        initial_c: None,
        expected_y: &y_data,
        expected_y_h: &y_h_data,
        expected_y_c: &y_c_data,
        sequence_lens: Some(&sequence_length),
        use_bias,
        use_peepholes,
        ..LstmCase::defaults()
    });
}

// LSTMTest.TestLSTMSequenceLengthShorterThanInputSequenceLength
#[test]
fn test_lstm_sequence_length_shorter_than_input_sequence_length() {
    let seq_len: i64 = 2;
    let batch_size: i64 = 1;

    let x_data: Vec<f32> = vec![-0.455351, -0.276391, -0.185934, -0.269585];

    let sequence_length: Vec<i32> = vec![1];

    let initial_h: Vec<f32> = vec![0.0, 0.0, -0.0306872, 0.028035];

    let initial_c: Vec<f32> = vec![0.0, 0.0, -0.07243599, 0.0467052];

    let y_data: Vec<f32> = vec![-0.0251062, 0.0561262, -0.0318928, 0.0762679, 0.0, 0.0, 0.0, 0.0];

    let y_h_data: Vec<f32> = vec![-0.0251062, 0.0561262, -0.0318928, 0.0762679];

    let direction = "bidirectional";

    let context = LstmOpContext2x1x2x2::new(direction);
    context.run_test(&LstmCase {
        x: &x_data,
        batch_size,
        seq_length: seq_len,
        initial_h: Some(&initial_h),
        initial_c: Some(&initial_c),
        expected_y: &y_data,
        expected_y_h: &y_h_data,
        expected_y_c: &[],
        sequence_lens: Some(&sequence_length),
        ..LstmCase::defaults()
    });
}

// LSTMTest.TestLSTMSequenceLengthShorterThanInputSequenceLengthNoP
#[test]
fn test_lstm_sequence_length_shorter_than_input_sequence_length_no_p() {
    let seq_len: i64 = 2;
    let batch_size: i64 = 1;

    let x_data: Vec<f32> = vec![-0.455351, -0.276391, -0.185934, -0.269585];

    let sequence_length: Vec<i32> = vec![1];

    let initial_h: Vec<f32> = vec![0.0, 0.0, -0.0306872, 0.028035];

    let initial_c: Vec<f32> = vec![0.0, 0.0, -0.07243599, 0.0467052];

    let y_data: Vec<f32> = vec![0.0415416, 0.0196912, 0.0295027, 0.03344, 0.0, 0.0, 0.0, 0.0];

    let y_h_data: Vec<f32> = vec![0.0415416, 0.0196912, 0.0295027, 0.03344];

    let direction = "bidirectional";

    let context = LstmOpContext2x1x2x2::new(direction);
    // CUDA implementation doesn't support peephole
    context.run_test(&LstmCase {
        x: &x_data,
        batch_size,
        seq_length: seq_len,
        initial_h: Some(&initial_h),
        initial_c: Some(&initial_c),
        expected_y: &y_data,
        expected_y_h: &y_h_data,
        expected_y_c: &[],
        sequence_lens: Some(&sequence_length),
        use_bias: false,
        ..LstmCase::defaults()
    });
}

// Doesn't work with CUDA 11.4 on Windows. Need investigation.
// LSTMTest.TestLSTMShorterSeqInMiddle (DISABLED_ only on CUDA under Windows)
#[test]
fn test_lstm_shorter_seq_in_middle() {
    let seq_len: i64 = 2;
    let batch_size: i64 = 3;
    let activations: Vec<&str> = vec!["sigmoid", "tanh", "tanh", "sigmoid", "tanh", "tanh"];

    let use_bias: bool = true;
    let use_peepholes: bool = false;

    let x_data: Vec<f32> = vec![
        -0.455351, -0.776391, 0.0, 0.0, 0.348763, 0.678345, -0.185934, -0.169585, 0.0, 0.0,
        0.078053, 0.163457,
    ];

    let sequence_length: Vec<i32> = vec![2, 1, 2];

    let y_data: Vec<f32> = vec![
        0.0290728,
        0.01765226,
        -0.06724346,
        0.02957184,
        -0.15355367,
        0.04701351,
        0.0184123,
        0.04093486,
        -0.06724346,
        0.02957184,
        -0.17994503,
        0.07397783,
        -0.02912546,
        0.04120104,
        0.0,
        0.0,
        -0.12768818,
        0.07457943,
        -0.04350187,
        0.03531464,
        0.0,
        0.0,
        -0.08877515,
        0.03413615,
    ];

    let y_h_data: Vec<f32> = vec![
        -0.0291254,
        0.04120104,
        -0.06724346,
        0.02957184,
        -0.12768818,
        0.07457943,
        0.0184123,
        0.04093486,
        -0.06724346,
        0.02957184,
        -0.17994503,
        0.07397783,
    ];

    let y_c_data: Vec<f32> = vec![
        -0.06609819,
        0.06838701,
        -0.14596788,
        0.04902556,
        -0.267686,
        0.12119407,
        0.0493445,
        0.07126625,
        -0.14596788,
        0.04902556,
        -0.34139895,
        0.11673255,
    ];

    let direction = "bidirectional";
    let context = LstmOpContext2x1x2x2::with(direction, &activations, &[], &[]);
    context.run_test(&LstmCase {
        x: &x_data,
        batch_size,
        seq_length: seq_len,
        initial_h: None,
        initial_c: None,
        expected_y: &y_data,
        expected_y_h: &y_h_data,
        expected_y_c: &y_c_data,
        sequence_lens: Some(&sequence_length),
        use_bias,
        use_peepholes,
        clip: 0.0,
        input_forget: false,
        has_clip: false,
    });
}

// Doesn't work with CUDA 11.4 on Windows. Need investigation.
// LSTMTest.TestLSTMZeroSeqInMiddle (DISABLED_ only on CUDA under Windows)
#[test]
fn test_lstm_zero_seq_in_middle() {
    let seq_len: i64 = 2;
    let batch_size: i64 = 4;
    let activations: Vec<&str> = vec!["sigmoid", "tanh", "tanh", "sigmoid", "tanh", "tanh"];

    let use_bias: bool = true;
    let use_peepholes: bool = false;

    let x_data: Vec<f32> = vec![
        -0.455351, -0.776391, 0.0, 0.0, 0.348763, 0.678345, 0.877836, 0.543859, -0.185934,
        -0.169585, 0.0, 0.0, 0.078053, 0.163457, 0.846098, 0.987531,
    ];

    let sequence_length: Vec<i32> = vec![2, 0, 1, 2];

    let y_data: Vec<f32> = vec![
        0.0290728,
        0.01765226,
        0.0,
        0.0,
        -0.15355367,
        0.04701351,
        -0.1295178,
        -0.00989562,
        0.0184123,
        0.04093486,
        0.0,
        0.0,
        -0.15355367,
        0.04701351,
        -0.17956293,
        0.01607513,
        -0.02912546,
        0.04120104,
        0.0,
        0.0,
        0.0,
        0.0,
        -0.2216235,
        0.03132058,
        -0.04350187,
        0.03531464,
        0.0,
        0.0,
        0.0,
        0.0,
        -0.1788558,
        0.01959856,
    ];

    let y_h_data: Vec<f32> = vec![
        -0.02912546,
        0.04120104,
        0.0,
        0.0,
        -0.15355367,
        0.04701351,
        -0.2216235,
        0.03132058,
        0.0184123,
        0.04093486,
        0.0,
        0.0,
        -0.15355367,
        0.04701351,
        -0.17956293,
        0.01607513,
    ];

    let y_c_data: Vec<f32> = vec![
        -0.06609819,
        0.06838701,
        0.0,
        0.0,
        -0.2894889,
        0.07438067,
        -0.39655977,
        0.05050645,
        0.0493445,
        0.07126625,
        0.0,
        0.0,
        -0.2894889,
        0.07438067,
        -0.3493141,
        0.02799958,
    ];

    let direction = "bidirectional";
    let context = LstmOpContext2x1x2x2::with(direction, &activations, &[], &[]);
    context.run_test(&LstmCase {
        x: &x_data,
        batch_size,
        seq_length: seq_len,
        initial_h: None,
        initial_c: None,
        expected_y: &y_data,
        expected_y_h: &y_h_data,
        expected_y_c: &y_c_data,
        sequence_lens: Some(&sequence_length),
        use_bias,
        use_peepholes,
        clip: 0.0,
        input_forget: false,
        has_clip: false,
    });
}

// Regression test for a model whose hidden_size attribute is inconsistent with the actual W
// weight tensor shape. ONNX shape inference/checker does not validate the relationship between
// hidden_size and the W/R weight shapes, so such a model previously reached the LSTM kernel and
// caused an out-of-bounds access. The kernel must now reject it up front via ValidateCommonRnnInputs,
// matching the behavior of the RNN and GRU kernels.
// LSTMTest.MismatchedWeightShapeIsRejected
#[test]
fn mismatched_weight_shape_is_rejected() {
    let mut test = OpTester::with_opset("LSTM", ORIGINAL_DEFAULT_OPSET);

    let seq_length: i64 = 1;
    let batch_size: i64 = 1;
    let input_size: i64 = 2;
    let hidden_size: i64 = 2; // attribute value; sizes the outputs and R
    let bogus_w_hidden: i64 = 3; // W is sized for a different (larger) hidden size

    test.add_attribute_strings("activations", &["sigmoid", "tanh", "tanh"]);
    test.add_attribute_string("direction", "forward");
    test.add_attribute_int("hidden_size", hidden_size);

    let x_dims: Vec<i64> = vec![seq_length, batch_size, input_size];
    let x_data: Vec<f32> = vec![0.1; (seq_length * batch_size * input_size) as usize];
    test.add_input::<f32>(&dims(&x_dims), &x_data);

    // W has 4 * bogus_w_hidden rows instead of 4 * hidden_size, which is inconsistent with the
    // hidden_size attribute.
    let w_dims: Vec<i64> = vec![1, 4 * bogus_w_hidden, input_size];
    let w_data: Vec<f32> = vec![0.1; (4 * bogus_w_hidden * input_size) as usize]; // 1 * 4 * ...
    test.add_input::<f32>(&dims(&w_dims), &w_data);

    let r_dims: Vec<i64> = vec![1, 4 * hidden_size, hidden_size];
    let r_data: Vec<f32> = vec![0.1; (4 * hidden_size * hidden_size) as usize]; // 1 * 4 * ...
    test.add_input::<f32>(&dims(&r_dims), &r_data);

    // Optional inputs left empty.
    test.add_optional_input_edge::<f32>(); // B
    test.add_optional_input_edge::<i32>(); // sequence_lens
    test.add_optional_input_edge::<f32>(); // initial_h
    test.add_optional_input_edge::<f32>(); // initial_c
    test.add_optional_input_edge::<f32>(); // P

    let y_dims: Vec<i64> = vec![seq_length, 1, batch_size, hidden_size];
    let y_data: Vec<f32> = vec![0.0; (seq_length * batch_size * hidden_size) as usize]; // seq_length * 1 * ...
    test.add_output::<f32>(&dims(&y_dims), &y_data);

    // Expect a clean validation error rather than a crash. The original skips two other providers, which do not
    // perform this validation.
    test.run_expect_failure("Input W must have shape");
}

// LSTMTest.SharedPrepackedWeights: two sessions of the same graph with W and R weights. The executor has no store of
// reordered weights shared between models, so the original's count of shared weights is not translated; each session
// reorders the same number of weights, as the original asserts.
#[test]
fn shared_prepacked_weights() {
    let seq_length: i64 = 2;
    let batch_size: i64 = 2;
    let input_size: i64 = 1;
    let hidden_size: i64 = 3;
    let num_directions: i64 = 1;

    let x_data: Vec<f32> = vec![1.0, 2.0, 10.0, 11.0];

    let w_data: Vec<f32> = vec![0.1, 0.2, 0.3, 0.4, 1.0, 2.0, 3.0, 4.0, 10.0, 11.0, 12.0, 13.0];

    let r_data: Vec<f32> = vec![0.1; (num_directions * 4 * hidden_size * hidden_size) as usize];

    let y_data: Vec<f32> = vec![
        0.28828835, 0.36581863, 0.45679406, 0.34526032, 0.4722086, 0.5585091, 0.84196719,
        0.89402526, 0.9107305, 0.8588283, 0.9070378, 0.92382453,
    ];

    let session = || {
        let mut test = OpTester::with_opset("LSTM", ORIGINAL_DEFAULT_OPSET);

        let activations: Vec<&str> = vec!["sigmoid", "tanh", "tanh"];

        test.add_attribute_strings("activations", &activations);

        test.add_attribute_string("direction", "forward");
        test.add_attribute_int("hidden_size", hidden_size);
        test.add_attribute_int("input_forget", 0);
        test.add_attribute_float("clip", 9999.0);

        let x_dims: Vec<i64> = vec![seq_length, batch_size, input_size];
        let w_dims: Vec<i64> = vec![num_directions, 4 * hidden_size, input_size];
        let r_dims: Vec<i64> = vec![num_directions, 4 * hidden_size, hidden_size];

        test.add_input::<f32>(&dims(&x_dims), &x_data);
        test.add_input_initializer::<f32>(&dims(&w_dims), &w_data, true); // Trigger pre-packing
        test.add_input_initializer::<f32>(&dims(&r_dims), &r_data, true); // Trigger pre-packing

        // B data
        test.add_optional_input_edge::<f32>();

        // sequence
        test.add_optional_input_edge::<i32>();

        // initial_h
        test.add_optional_input_edge::<f32>();

        // initial_c
        test.add_optional_input_edge::<f32>();

        // P_data
        test.add_optional_input_edge::<f32>();

        let y_dims: Vec<i64> = vec![seq_length, num_directions, batch_size, hidden_size];
        test.add_output::<f32>(&dims(&y_dims), &y_data);

        // Y_h
        test.add_optional_output_edge::<f32>();

        // Y_c
        test.add_optional_output_edge::<f32>();

        test.run();
        test.pre_packed_weights()
    };

    // Session 1
    let number_of_pre_packed_weights_counter_session_1 = session();

    // Session 2: the same number of weights pre-packed in both sessions
    let number_of_pre_packed_weights_counter_session_2 = session();
    assert_eq!(
        number_of_pre_packed_weights_counter_session_1,
        number_of_pre_packed_weights_counter_session_2
    );
}
