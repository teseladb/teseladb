// Origin: 7467ab9b8994d6ff443905c1e6f1a3a8737720f494c26c3b43884e9427c64527
//! The original's tests of `test/contrib_ops/attention_lstm_op_test.cc`, translated (026 FR-117, FR-128): each test
//! keeps its name, opset, data
//! and expected values.
//! The original's helpers (`RunAttnLstmTest`, `ConcatDup`, `ConcatLastDim`, `Transpose2D`, `ConvertBatchSeqToSeqBatch`
//! and `ConvertIcfoToIofc`) are translated with them; `RunAttnLstmTest` keeps the defaults every test leaves past
//! `direction`: no clip (the largest float), no forget coupling, the default activations, no peephole weights and no
//! initial states. The script that wrote the data (`attention_lstm_data_gen.py`) stays out.

use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::tests::support::OpTester;

/// The inputs of the original's `RunAttnLstmTest` past its first six.
struct AttnLstmCase<'a> {
    mw_data: &'a [f32],
    qw_data: &'a [f32],
    attn_v_data: &'a [f32],
    m_data: &'a [f32],
    memory_sequence_lengths: Option<&'a [i32]>,
    attn_layer_weights: Option<&'a [f32]>,
    x_depth: usize,
    batch_size: usize,
    hidden_size: usize,
    seq_length: usize,
    memory_max_time: usize,
    memory_depth: usize,
    am_attn_size: usize,
    aw_attn_size: usize,
    b_data: Option<&'a [f32]>,
    sequence_lengths: Option<&'a [i32]>,
    direction: &'a str,
}

/// The original's `RunAttnLstmTest` with its defaults past `direction` (`clip` -9999 for none, `output_sequence`,
/// no `input_forget`, the default activations), with no peephole weights and no initial states as every test gives.
fn run_attn_lstm_test(
    x_data: &[f32],
    w_data: &[f32],
    r_data: &[f32],
    y_data: &[f32],
    y_h_data: &[f32],
    y_c_data: &[f32],
    case: &AttnLstmCase<'_>,
) {
    let input_size = case.x_depth + case.aw_attn_size;
    let hidden_size = case.hidden_size;
    let batch_size = case.batch_size;
    let mut test = OpTester::with_domain("AttnLSTM", 1, ONNX_DOMAIN_CONTRIB);
    let num_directions: usize = if case.direction == "bidirectional" { 2 } else { 1 };
    let mut activations = vec!["sigmoid", "tanh", "tanh"];
    if num_directions == 2 && activations.len() == 3 {
        activations = activations.repeat(2);
    }
    test.add_attribute_strings("activations", &activations);
    test.add_attribute_string("direction", case.direction);
    test.add_attribute_int("hidden_size", hidden_size as i64);
    test.add_attribute_int("input_forget", 0);
    // A clip below zero is none: the largest float.
    test.add_attribute_float("clip", f32::MAX);

    test.add_input::<f32>(&[case.seq_length, batch_size, case.x_depth], x_data);
    test.add_input::<f32>(&[num_directions, 4 * hidden_size, input_size], w_data);
    test.add_input::<f32>(&[num_directions, 4 * hidden_size, hidden_size], r_data);
    match case.b_data {
        Some(b) => test.add_input::<f32>(&[num_directions, 8 * hidden_size], b),
        None => test.add_optional_input_edge::<f32>(),
    };
    match case.sequence_lengths {
        Some(lens) => test.add_input::<i32>(&[batch_size], lens),
        None => test.add_optional_input_edge::<i32>(),
    };
    // No initial_h, initial_c nor P.
    test.add_optional_input_edge::<f32>();
    test.add_optional_input_edge::<f32>();
    test.add_optional_input_edge::<f32>();
    test.add_input::<f32>(&[num_directions, hidden_size, case.am_attn_size], case.qw_data);
    test.add_input::<f32>(&[num_directions, case.memory_depth, case.am_attn_size], case.mw_data);
    test.add_input::<f32>(&[num_directions, case.am_attn_size], case.attn_v_data);
    test.add_input::<f32>(&[batch_size, case.memory_max_time, case.memory_depth], case.m_data);
    match case.memory_sequence_lengths {
        Some(lens) => test.add_input::<i32>(&[batch_size], lens),
        None => test.add_optional_input_edge::<i32>(),
    };
    match case.attn_layer_weights {
        Some(aw) => test.add_input::<f32>(
            &[num_directions, case.memory_depth + hidden_size, case.aw_attn_size],
            aw,
        ),
        None => test.add_optional_input_edge::<i32>(),
    };
    if y_data.is_empty() {
        test.add_optional_output_edge::<f32>();
    } else {
        test.add_output::<f32>(&[case.seq_length, num_directions, batch_size, hidden_size], y_data);
    }
    if y_h_data.is_empty() {
        test.add_optional_output_edge::<f32>();
    } else {
        test.add_output::<f32>(&[num_directions, batch_size, hidden_size], y_h_data);
    }
    if y_c_data.is_empty() {
        test.add_optional_output_edge::<f32>();
    } else {
        test.add_output::<f32>(&[num_directions, batch_size, hidden_size], y_c_data);
    }
    test.run();
}

/// The original's `ConcatDup`: `src` twice.
fn concat_dup(src: &[f32]) -> Vec<f32> {
    src.repeat(2)
}

/// The original's `ConcatLastDim`: each run of `depth` values of `a` followed by the same run of `b`.
fn concat_last_dim(a: &[f32], b: &[f32], depth: usize) -> Vec<f32> {
    a.chunks(depth).zip(b.chunks(depth)).flat_map(|(x, y)| x.iter().chain(y).copied()).collect()
}

/// The original's `Transpose2D`.
fn transpose_2d(src: &[f32], num_rows: usize, num_cols: usize) -> Vec<f32> {
    let mut dst = vec![0.0; src.len()];
    let mut pos = 0;
    for x in 0..num_rows {
        for y in 0..num_cols {
            dst[y * num_rows + x] = src[pos];
            pos += 1;
        }
    }
    dst
}

/// The original's `ConvertBatchSeqToSeqBatch`.
fn convert_batch_seq_to_seq_batch(
    bs: &[f32],
    batch_size: usize,
    max_step: usize,
    depth: usize,
) -> Vec<f32> {
    let mut sb = vec![0.0; bs.len()];
    let mut pos = 0;
    for b in 0..batch_size {
        for t in 0..max_step {
            for i in 0..depth {
                sb[t * batch_size * depth + b * depth + i] = bs[pos];
                pos += 1;
            }
        }
    }
    sb
}

/// The original's `ConvertIcfoToIofc`: each row of `4 * cell_hidden_size` from the gates I, C, F, O to I, O, F, C.
fn convert_icfo_to_iofc(icfo: &[f32], cell_hidden_size: usize) -> Vec<f32> {
    let h = cell_hidden_size;
    icfo.chunks(4 * h)
        .flat_map(|src| {
            src[0..h]
                .iter()
                .chain(&src[3 * h..4 * h])
                .chain(&src[2 * h..3 * h])
                .chain(&src[h..2 * h])
        })
        .copied()
        .collect()
}

// Settings for this group of test data
const BATCH_SIZE: usize = 1;
const MEMORY_MAX_STEP: usize = 3;
const MEMORY_DEPTH: usize = 3;
const INPUT_MAX_STEP: usize = 3;
const INPUT_ONLY_DEPTH: usize = 3;
const AM_ATTN_SIZE: usize = 2;
const CELL_HIDDEN_SIZE: usize = 3;
const AW_ATTN_SIZE: usize = 2;
const INPUT_SIZE: usize = INPUT_ONLY_DEPTH + AW_ATTN_SIZE;

// [batch_size=1, memory_max_step=3, memory_depth=3]
const S_M_DATA: [f32; 9] = [0.1, -0.25, 1.0, 1.0, -1.0, -1.5, 1.0, 0.25, -0.125];
const S_M_2BATCH: [f32; 18] = [
    0.1, -0.25, 1.0, 1.0, -1.0, -1.5, 1.0, 0.25, -0.125, 0.1, -0.25, 0.5, -0.25, -1.25, 0.25, -1.0,
    1.5, -1.25,
];

// real seq lens for memory
const S_MEM_SEQ_LENGTHS: [i32; 1] = [3];
const S_MEM_SEQ_LENGTHS_2BATCH: [i32; 2] = [3, 2];

// [batch_size=1, input_max_step=3, input_only_depth=3]
const S_X_T_DATA: [f32; 9] = [0.25, -1.5, 1.0, 0.25, -0.5, -1.5, 0.1, 1.5, 0.25];

// real seq lens for X
const S_SEQ_LENGTHS: [i32; 1] = [3];

// [num_directions, memory_depth=3, am_attn_size=2]
const S_MEMORY_LAYER_WEIGHT: [f32; 6] = [4.0, 2.0, 0.5, -8.0, -2.0, -2.0];

// [num_directions, query_depth(cell_hidden_size)=3, am_attn_size=2]
const S_QUERY_LAYER_WEIGHT: [f32; 6] = [-0.125, -0.25, 0.1, -0.125, -0.5, 1.5];

// [num_directions, memory_depth+cell_hidden_size=3+3=6, aw_attn_size=2]
const S_ATTN_LAYER_WEIGHT: [f32; 12] =
    [1.5, 1.0, 0.1, -0.25, 0.1, 1.0, -0.25, -0.125, -1.5, -1.5, -0.25, 1.5];

//[2]
const S_ATTN_V: [f32; 2] = [-0.25, 0.1];

// lstm kernel weights, [8, 12]  8 = x_depth + aw_attn_size + cell_hidden_size, 12 = 4 * cell_hidden_size (ijfo)
const S_WR_T_DATA_ICFO: [f32; 96] = [
    //  ---- x_depth lines of attention input weight
    -1.0, -1.5, -0.5, -1.5, 0.1, -0.5, 0.5, -1.5, -0.25, 1.0, -0.125, -0.25, //
    -1.0, -0.5, 0.25, -0.125, -0.25, -1.0, 1.5, 1.0, -1.5, 0.25, 0.5, 0.5, //
    1.5, -0.5, -1.0, -0.5, 0.1, 1.0, 0.1, -0.5, -0.125, -1.5, 0.1, 1.5, //
    //  ---- aw_attn_size lines of attention input weight
    1.0, -0.5, -0.5, -1.5, -0.125, -0.125, 0.25, -0.25, -0.25, 0.1, -0.5, -0.25, //
    0.25, -0.5, 0.1, -0.5, -0.25, 0.25, 0.1, 0.5, -1.5, -0.125, 1.5, 0.5, //
    //  ---- cell_hidden_size lines of attention input weight
    -1.5, 1.0, 0.1, -0.5, -1.5, 0.5, -1.0, 0.25, -0.25, 1.0, 0.25, 0.5, //
    -0.125, 0.1, -1.0, -1.0, 0.1, 1.5, -1.5, 0.1, 1.5, 0.5, 0.25, 1.0, //
    1.0, -1.5, -0.25, 0.5, -0.25, 1.0, -1.0, 0.25, -0.5, 0.5, -1.5, 0.5,
];

// lstm_cell_bias, [12] = 4 * 3, the recurrent half of zeros the format adds
const S_LSTM_CELL_BIAS_ICFO: [f32; 24] = [
    0.25, -0.25, 0.1, 1.0, 1.5, -1.5, 1.5, -1.0, -0.25, 1.0, -0.25, 1.0, //
    0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
];

/// The size of W among the rows of `S_WR_T_DATA_ICFO`: x_depth + aw_attn_size rows of 12.
const W_DATA_SIZE: usize = 5 * 12;

/// W and R in the format's layout and B, from the weights of the original's data: `zero_attention_input` puts zero
/// in the rows of W that weigh the attention, as the original's first test does.
fn weights(zero_attention_input: bool) -> (Vec<f32>, Vec<f32>, Vec<f32>) {
    let wr_t_data = convert_icfo_to_iofc(&S_WR_T_DATA_ICFO, CELL_HIDDEN_SIZE);
    let mut w_t_data = wr_t_data[..W_DATA_SIZE].to_vec();
    if zero_attention_input {
        // Fake zero for attention input weight now
        w_t_data[3 * 12..W_DATA_SIZE].fill(0.0);
    }
    let r_t_data = &wr_t_data[W_DATA_SIZE..];
    // transpose W and R to the format's layout
    let w_data = transpose_2d(&w_t_data, INPUT_SIZE, 4 * CELL_HIDDEN_SIZE);
    let r_data = transpose_2d(r_t_data, CELL_HIDDEN_SIZE, 4 * CELL_HIDDEN_SIZE);
    let b_data = convert_icfo_to_iofc(&S_LSTM_CELL_BIAS_ICFO, CELL_HIDDEN_SIZE);
    (w_data, r_data, b_data)
}

/// The case of the original's one-batch tests.
fn one_batch_case<'a>(
    attn_layer_weights: &'a [f32],
    b_data: &'a [f32],
    sequence_lengths: &'a [i32],
    direction: &'a str,
) -> AttnLstmCase<'a> {
    AttnLstmCase {
        mw_data: &S_MEMORY_LAYER_WEIGHT,
        qw_data: &S_QUERY_LAYER_WEIGHT,
        attn_v_data: &S_ATTN_V,
        m_data: &S_M_DATA,
        memory_sequence_lengths: Some(&S_MEM_SEQ_LENGTHS),
        attn_layer_weights: Some(attn_layer_weights),
        x_depth: INPUT_ONLY_DEPTH,
        batch_size: BATCH_SIZE,
        hidden_size: CELL_HIDDEN_SIZE,
        seq_length: INPUT_MAX_STEP,
        memory_max_time: MEMORY_MAX_STEP,
        memory_depth: MEMORY_DEPTH,
        am_attn_size: AM_ATTN_SIZE,
        aw_attn_size: AW_ATTN_SIZE,
        b_data: Some(b_data),
        sequence_lengths: Some(sequence_lengths),
        direction,
    }
}

// AttnLSTMTest.ForwardLstmWithBahdanauAMZeroAttention
#[test]
fn forward_lstm_with_bahdanau_am_zero_attention() {
    let x_data =
        convert_batch_seq_to_seq_batch(&S_X_T_DATA, BATCH_SIZE, INPUT_MAX_STEP, INPUT_ONLY_DEPTH);
    // clear attention layer weight, so that no attention value will be in effect
    let zero_attn_layer_weight = vec![0.0f32; S_ATTN_LAYER_WEIGHT.len()];
    let (w_data, r_data, b_data) = weights(true);
    // [1, 3, 3]
    let y_t_data = [
        0.09783631,
        0.10562542,
        0.116753615,
        0.27782977,
        0.1664629,
        -0.119725525,
        0.2444764,
        0.3443432,
        -0.47012207,
    ];
    // convert to the format's output layout, the same in this case.
    let y_data =
        convert_batch_seq_to_seq_batch(&y_t_data, BATCH_SIZE, INPUT_MAX_STEP, CELL_HIDDEN_SIZE);
    let case = one_batch_case(&zero_attn_layer_weight, &b_data, &S_SEQ_LENGTHS, "forward");
    run_attn_lstm_test(&x_data, &w_data, &r_data, &y_data, &[], &[], &case);
}

// AttnLSTMTest.ForwardLstmWithBahdanauAM
#[test]
fn forward_lstm_with_bahdanau_am() {
    let x_data =
        convert_batch_seq_to_seq_batch(&S_X_T_DATA, BATCH_SIZE, INPUT_MAX_STEP, INPUT_ONLY_DEPTH);
    let (w_data, r_data, b_data) = weights(false);
    // [1, 3, 3]
    let y_t_data = [
        0.09783631,
        0.10562542,
        0.116753615,
        0.23610786,
        0.19571699,
        -0.13397388,
        -0.029754376,
        0.27432585,
        -0.3879932,
    ];
    let y_data =
        convert_batch_seq_to_seq_batch(&y_t_data, BATCH_SIZE, INPUT_MAX_STEP, CELL_HIDDEN_SIZE);
    let case = one_batch_case(&S_ATTN_LAYER_WEIGHT, &b_data, &S_SEQ_LENGTHS, "forward");
    run_attn_lstm_test(&x_data, &w_data, &r_data, &y_data, &[], &[], &case);
}

// AttnLSTMTest.ForwardLstmWithBahdanauAMShortenSeqLength
#[test]
fn forward_lstm_with_bahdanau_am_shorten_seq_length() {
    let x_data =
        convert_batch_seq_to_seq_batch(&S_X_T_DATA, BATCH_SIZE, INPUT_MAX_STEP, INPUT_ONLY_DEPTH);
    let (w_data, r_data, b_data) = weights(false);
    // [1, 3, 3]
    let y_t_data =
        [0.09783631, 0.10562542, 0.116753615, 0.23610786, 0.19571699, -0.13397388, 0.0, 0.0, 0.0];
    let y_data =
        convert_batch_seq_to_seq_batch(&y_t_data, BATCH_SIZE, INPUT_MAX_STEP, CELL_HIDDEN_SIZE);
    let shorten_seq_len = [2];
    let case = one_batch_case(&S_ATTN_LAYER_WEIGHT, &b_data, &shorten_seq_len, "forward");
    run_attn_lstm_test(&x_data, &w_data, &r_data, &y_data, &[], &[], &case);
}

// AttnLSTMTest.ReverseLstmWithBahdanauAMShortenSeqLength
#[test]
fn reverse_lstm_with_bahdanau_am_shorten_seq_length() {
    let x_data =
        convert_batch_seq_to_seq_batch(&S_X_T_DATA, BATCH_SIZE, INPUT_MAX_STEP, INPUT_ONLY_DEPTH);
    let (w_data, r_data, b_data) = weights(false);
    // [1, 3, 3]
    let y_t_data =
        [-0.22953735, 0.13648874, -0.41459122, 0.12711957, 0.16473112, -0.1136849, 0.0, 0.0, 0.0];
    let y_data =
        convert_batch_seq_to_seq_batch(&y_t_data, BATCH_SIZE, INPUT_MAX_STEP, CELL_HIDDEN_SIZE);
    let shorten_seq_len = [2];
    let case = one_batch_case(&S_ATTN_LAYER_WEIGHT, &b_data, &shorten_seq_len, "reverse");
    run_attn_lstm_test(&x_data, &w_data, &r_data, &y_data, &[], &[], &case);
}

// AttnLSTMTest.BidirectionLstmWithBahdanauAMShortenSeqLength
#[test]
fn bidirection_lstm_with_bahdanau_am_shorten_seq_length() {
    let x_data =
        convert_batch_seq_to_seq_batch(&S_X_T_DATA, BATCH_SIZE, INPUT_MAX_STEP, INPUT_ONLY_DEPTH);
    let (w_data, r_data, b_data) = weights(false);
    // concat the two result sequences of the data
    let y_data = concat_last_dim(
        &convert_batch_seq_to_seq_batch(
            &[
                0.09783631,
                0.10562542,
                0.116753615,
                0.23610786,
                0.19571699,
                -0.13397388,
                0.0,
                0.0,
                0.0,
            ],
            BATCH_SIZE,
            INPUT_MAX_STEP,
            CELL_HIDDEN_SIZE,
        ),
        &convert_batch_seq_to_seq_batch(
            &[
                -0.22953735,
                0.13648874,
                -0.41459122,
                0.12711957,
                0.16473112,
                -0.1136849,
                0.0,
                0.0,
                0.0,
            ],
            BATCH_SIZE,
            INPUT_MAX_STEP,
            CELL_HIDDEN_SIZE,
        ),
        CELL_HIDDEN_SIZE * BATCH_SIZE,
    );
    let shorten_seq_len = [2];
    let d_w_data = concat_dup(&w_data);
    let d_r_data = concat_dup(&r_data);
    let d_b_data = concat_dup(&b_data);
    let d_memory_layer_weight = concat_dup(&S_MEMORY_LAYER_WEIGHT);
    let d_query_layer_weight = concat_dup(&S_QUERY_LAYER_WEIGHT);
    let d_attn_v = concat_dup(&S_ATTN_V);
    let d_attn_layer_weight = concat_dup(&S_ATTN_LAYER_WEIGHT);
    let case = AttnLstmCase {
        mw_data: &d_memory_layer_weight,
        qw_data: &d_query_layer_weight,
        attn_v_data: &d_attn_v,
        ..one_batch_case(&d_attn_layer_weight, &d_b_data, &shorten_seq_len, "bidirectional")
    };
    run_attn_lstm_test(&x_data, &d_w_data, &d_r_data, &y_data, &[], &[], &case);
}

// AttnLSTMTest.BidirectionLstmWithBahdanauAM2BatchShortenSeqLen
#[test]
fn bidirection_lstm_with_bahdanau_am_2_batch_shorten_seq_len() {
    const BATCH2_SIZE: usize = 2;
    const INPUT_MAX_STEP4: usize = 4;
    let s_x_t_2batch = [
        0.25, -1.5, 1.0, 0.25, -0.5, -1.5, 0.1, 1.5, 0.25, 0.0, 0.0, 0.0, 0.1, -0.125, 0.25, -0.5,
        0.25, 0.1, 1.0, 0.5, -1.5, 0.0, 0.0, 0.0,
    ];
    let s_seq_lengths_2batch = [3, 2];
    let x_data = convert_batch_seq_to_seq_batch(
        &s_x_t_2batch,
        BATCH2_SIZE,
        INPUT_MAX_STEP4,
        INPUT_ONLY_DEPTH,
    );
    let (w_data, r_data, b_data) = weights(false);
    // concat the two result sequences of the data
    let y_data = concat_last_dim(
        &convert_batch_seq_to_seq_batch(
            &[
                0.09783631,
                0.10562542,
                0.116753615,
                0.23610786,
                0.19571699,
                -0.13397388,
                -0.029754376,
                0.27432585,
                -0.3879932,
                0.0,
                0.0,
                0.0,
                0.26107088,
                0.14469272,
                -0.27427346,
                -0.27231365,
                0.32458442,
                -0.29821548,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
            ],
            BATCH2_SIZE,
            INPUT_MAX_STEP4,
            CELL_HIDDEN_SIZE,
        ),
        &convert_batch_seq_to_seq_batch(
            &[
                -0.24887384,
                0.13906404,
                -0.59631264,
                0.13467461,
                0.25546598,
                -0.11932035,
                0.10030812,
                0.110956885,
                -0.43895692,
                0.0,
                0.0,
                0.0,
                -0.23002802,
                0.23088014,
                -0.19342111,
                0.32821107,
                0.23019563,
                -0.3777861,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
            ],
            BATCH2_SIZE,
            INPUT_MAX_STEP4,
            CELL_HIDDEN_SIZE,
        ),
        CELL_HIDDEN_SIZE * BATCH2_SIZE,
    );
    let d_w_data = concat_dup(&w_data);
    let d_r_data = concat_dup(&r_data);
    let d_b_data = concat_dup(&b_data);
    let d_memory_layer_weight = concat_dup(&S_MEMORY_LAYER_WEIGHT);
    let d_query_layer_weight = concat_dup(&S_QUERY_LAYER_WEIGHT);
    let d_attn_v = concat_dup(&S_ATTN_V);
    let d_attn_layer_weight = concat_dup(&S_ATTN_LAYER_WEIGHT);
    let case = AttnLstmCase {
        mw_data: &d_memory_layer_weight,
        qw_data: &d_query_layer_weight,
        attn_v_data: &d_attn_v,
        m_data: &S_M_2BATCH,
        memory_sequence_lengths: Some(&S_MEM_SEQ_LENGTHS_2BATCH),
        batch_size: BATCH2_SIZE,
        seq_length: INPUT_MAX_STEP4,
        ..one_batch_case(&d_attn_layer_weight, &d_b_data, &s_seq_lengths_2batch, "bidirectional")
    };
    run_attn_lstm_test(&x_data, &d_w_data, &d_r_data, &y_data, &[], &[], &case);
}
