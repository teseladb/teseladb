//! AttnLSTM with no attention is the LSTM (026 T374): with the rows of `W` that weigh the attention and the attention
//! layer at zero, the attention state stays zero and each step is the LSTM's. The paths the original's tests leave
//! out (no bias, peepholes, initial states, `input_forget`, no `Y`) are checked against the LSTM kernel.

use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::tests::support::{OpTester, uniform};

const SEQ: usize = 3;
const BATCH: usize = 2;
const X_DEPTH: usize = 3;
const HIDDEN: usize = 3;
const MEMORY_STEPS: usize = 3;
const MEMORY_DEPTH: usize = 3;
const AM_ATTN: usize = 2;
const AW_ATTN: usize = 2;

/// The options of a run.
#[derive(Clone, Copy)]
struct Options {
    direction: &'static str,
    bias: bool,
    peepholes: bool,
    initial_states: bool,
    input_forget: bool,
    y: bool,
    /// Whether the node has the attention layer's weights.
    attention_layer: bool,
}

const PLAIN: Options = Options {
    direction: "forward",
    bias: true,
    peepholes: false,
    initial_states: false,
    input_forget: false,
    y: true,
    attention_layer: true,
};

fn directions(o: Options) -> usize {
    if o.direction == "bidirectional" { 2 } else { 1 }
}

/// The inputs shared by both nodes: X, the weights of X in `W`, R, B, the lengths, `initial_h`, `initial_c`, P.
struct Shared {
    x: Vec<f32>,
    w_x: Vec<f32>,
    r: Vec<f32>,
    b: Vec<f32>,
    initial: Vec<f32>,
    p: Vec<f32>,
}

fn shared(nd: usize) -> Shared {
    Shared {
        x: uniform(1, SEQ * BATCH * X_DEPTH, -1.0, 1.0),
        w_x: uniform(2, nd * 4 * HIDDEN * X_DEPTH, -0.5, 0.5),
        r: uniform(3, nd * 4 * HIDDEN * HIDDEN, -0.5, 0.5),
        b: uniform(4, nd * 8 * HIDDEN, -0.2, 0.2),
        initial: uniform(5, nd * BATCH * HIDDEN, -0.5, 0.5),
        p: uniform(6, nd * 3 * HIDDEN, -0.5, 0.5),
    }
}

/// Adds the attributes and the inputs the two operators share, `W` of `w` with rows of `columns`.
fn common(t: &mut OpTester, o: Options, s: &Shared, w: &[f32], columns: usize) {
    let nd = directions(o);
    t.add_attribute_string("direction", o.direction);
    t.add_attribute_int("hidden_size", HIDDEN as i64);
    t.add_attribute_int("input_forget", i64::from(o.input_forget));
    t.add_input::<f32>(&[SEQ, BATCH, X_DEPTH], &s.x);
    t.add_input::<f32>(&[nd, 4 * HIDDEN, columns], w);
    t.add_input::<f32>(&[nd, 4 * HIDDEN, HIDDEN], &s.r);
    if o.bias {
        t.add_input::<f32>(&[nd, 8 * HIDDEN], &s.b);
    } else {
        t.add_optional_input_edge::<f32>();
    }
    t.add_input::<i32>(&[BATCH], &[3, 2]);
    if o.initial_states {
        t.add_input::<f32>(&[nd, BATCH, HIDDEN], &s.initial);
        t.add_input::<f32>(&[nd, BATCH, HIDDEN], &s.initial);
    } else {
        t.add_optional_input_edge::<f32>();
        t.add_optional_input_edge::<f32>();
    }
    if o.peepholes {
        t.add_input::<f32>(&[nd, 3 * HIDDEN], &s.p);
    } else {
        t.add_optional_input_edge::<f32>();
    }
}

fn outputs(t: &mut OpTester, o: Options) {
    let nd = directions(o);
    if o.y {
        t.add_output::<f32>(&[SEQ, nd, BATCH, HIDDEN], &vec![0.0; SEQ * nd * BATCH * HIDDEN]);
    } else {
        t.add_optional_output_edge::<f32>();
    }
    t.add_output::<f32>(&[nd, BATCH, HIDDEN], &vec![0.0; nd * BATCH * HIDDEN]);
    t.add_output::<f32>(&[nd, BATCH, HIDDEN], &vec![0.0; nd * BATCH * HIDDEN]);
}

fn values(t: &mut OpTester) -> Vec<Vec<f32>> {
    let out = t.outputs().expect("the node runs");
    out.iter().map(|t| t.as_slice::<f32>().expect("floats").to_vec()).collect()
}

/// The outputs of AttnLSTM whose attention is zero.
fn attn_lstm(o: Options) -> Vec<Vec<f32>> {
    let nd = directions(o);
    let s = shared(nd);
    // Without the attention layer the attention is the context of the memory, of its depth.
    let attention = if o.attention_layer { AW_ATTN } else { MEMORY_DEPTH };
    let columns = X_DEPTH + attention;
    // Each row of W: the weights of X, then zeros for the attention.
    let w: Vec<f32> = s
        .w_x
        .chunks(X_DEPTH)
        .flat_map(|row| row.iter().copied().chain(std::iter::repeat_n(0.0, attention)))
        .collect();
    let mut t = OpTester::with_domain("AttnLSTM", 1, ONNX_DOMAIN_CONTRIB);
    common(&mut t, o, &s, &w, columns);
    t.add_input::<f32>(&[nd, HIDDEN, AM_ATTN], &uniform(7, nd * HIDDEN * AM_ATTN, -0.5, 0.5));
    t.add_input::<f32>(
        &[nd, MEMORY_DEPTH, AM_ATTN],
        &uniform(8, nd * MEMORY_DEPTH * AM_ATTN, -0.5, 0.5),
    );
    t.add_input::<f32>(&[nd, AM_ATTN], &uniform(9, nd * AM_ATTN, -0.5, 0.5));
    t.add_input::<f32>(
        &[BATCH, MEMORY_STEPS, MEMORY_DEPTH],
        &uniform(10, BATCH * MEMORY_STEPS * MEMORY_DEPTH, -1.0, 1.0),
    );
    t.add_input::<i32>(&[BATCH], &[3, 2]);
    if o.attention_layer {
        t.add_input::<f32>(
            &[nd, MEMORY_DEPTH + HIDDEN, AW_ATTN],
            &vec![0.0; nd * (MEMORY_DEPTH + HIDDEN) * AW_ATTN],
        );
    } else {
        t.add_optional_input_edge::<f32>();
    }
    outputs(&mut t, o);
    values(&mut t)
}

/// The outputs of the LSTM on the same inputs.
fn lstm(o: Options) -> Vec<Vec<f32>> {
    let s = shared(directions(o));
    let mut t = OpTester::with_opset("LSTM", 14);
    common(&mut t, o, &s, &s.w_x, X_DEPTH);
    outputs(&mut t, o);
    values(&mut t)
}

fn assert_same(o: Options, what: &str) {
    let (got, want) = (attn_lstm(o), lstm(o));
    assert_eq!(got.len(), want.len(), "{what}: outputs");
    for (i, (g, w)) in got.iter().zip(&want).enumerate() {
        assert_eq!(g.len(), w.len(), "{what}: output {i}");
        for (a, b) in g.iter().zip(w) {
            assert!((a - b).abs() <= 1e-5, "{what}: output {i}: {g:?} against {w:?}");
        }
    }
}

#[test]
fn with_no_attention_it_is_the_lstm() {
    assert_same(PLAIN, "plain");
}

#[test]
fn with_no_bias_it_is_the_lstm() {
    assert_same(Options { bias: false, ..PLAIN }, "no bias");
}

#[test]
fn with_peepholes_it_is_the_lstm() {
    assert_same(Options { peepholes: true, ..PLAIN }, "peepholes");
    assert_same(Options { peepholes: true, input_forget: true, ..PLAIN }, "peepholes, coupled");
}

#[test]
fn with_initial_states_it_is_the_lstm() {
    assert_same(Options { initial_states: true, ..PLAIN }, "initial states");
}

#[test]
fn with_the_forget_gate_coupled_it_is_the_lstm() {
    assert_same(Options { input_forget: true, ..PLAIN }, "input_forget");
}

#[test]
fn without_y_it_gives_the_final_states_of_the_lstm() {
    for direction in ["forward", "reverse", "bidirectional"] {
        assert_same(Options { direction, y: false, ..PLAIN }, direction);
    }
}

#[test]
fn every_path_at_once_in_both_directions_is_the_lstm() {
    let o = Options {
        direction: "bidirectional",
        bias: false,
        peepholes: true,
        initial_states: true,
        input_forget: false,
        y: true,
        attention_layer: true,
    };
    assert_same(o, "all");
}

/// Without the attention layer the attention is the memory's context; with its rows of W at zero the run is still
/// the LSTM's.
#[test]
fn without_the_attention_layer_it_is_the_lstm() {
    for direction in ["forward", "bidirectional"] {
        assert_same(Options { direction, attention_layer: false, ..PLAIN }, direction);
    }
}
