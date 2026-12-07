//! The checks of the inputs of AttnLSTM (026 T268, T374), called with shapes alone: each refusal with the
//! original's message, on a forward node of hidden size 2 over a memory of depth 5.

use teseladb_infer_math::platform::FloatKernel;

use super::{DeepCpuAttnLstmOp, Shapes};
use crate::rnn::helpers::Direction;

fn op() -> DeepCpuAttnLstmOp {
    DeepCpuAttnLstmOp {
        direction: Direction::Forward,
        num_directions: 1,
        hidden_size: 2,
        clip: f32::MAX,
        input_forget: false,
        activations: Vec::new(),
        kernel: FloatKernel::scalar(),
    }
}

/// Batch 1, 2 steps of 3 inputs; a memory of 4 steps of depth 5, attention of 6 and an attention layer of 3, so
/// each step's LSTM input is 3 + 3 wide.
fn shapes() -> Shapes {
    Shapes {
        x: vec![2, 1, 3],
        w: vec![1, 8, 6],
        r: vec![1, 8, 2],
        b: Some(vec![1, 16]),
        sequence_lens: Some(vec![1]),
        initial_h: Some(vec![1, 1, 2]),
        initial_c: Some(vec![1, 1, 2]),
        p: Some(vec![1, 6]),
        query_layer: vec![1, 2, 6],
        memory_layer: vec![1, 5, 6],
        v: vec![1, 6],
        memory: vec![1, 4, 5],
        memory_seq_lens: Some(vec![1]),
        attn_layer: Some(vec![1, 7, 3]),
    }
}

const LENS: (Option<&[i32]>, Option<&[i32]>) = (Some(&[2]), Some(&[4]));

fn refusal(s: &Shapes, lens: (Option<&[i32]>, Option<&[i32]>)) -> String {
    match op().validate_inputs(s, lens) {
        Err(e) => e.to_string(),
        Ok(()) => panic!("accepted"),
    }
}

#[test]
fn accepts_consistent_shapes_with_and_without_the_optional_inputs() {
    op().validate_inputs(&shapes(), LENS).unwrap();
    let bare = Shapes {
        b: None,
        sequence_lens: None,
        initial_h: None,
        initial_c: None,
        p: None,
        memory_seq_lens: None,
        attn_layer: None,
        // Without an attention layer the extra input is the memory's depth.
        w: vec![1, 8, 8],
        ..shapes()
    };
    op().validate_inputs(&bare, (None, None)).unwrap();
}

#[test]
fn refuses_the_attention_shapes() {
    let cases: [(fn(&mut Shapes), &str); 16] = [
        (
            |s| s.memory = vec![1, 4],
            "Attention mechanism memory shape error! Expected: {1}, actural: {1,4}",
        ),
        (
            |s| s.memory = vec![2, 4, 5],
            "Attention mechanism memory shape error! Expected: {1}, actural: {2,4,5}",
        ),
        (
            |s| s.memory_seq_lens = Some(vec![1, 1]),
            "Attention mechanism memory sequence lengths must have shape {1}, actural: {1,1}",
        ),
        (
            |s| s.memory_seq_lens = Some(vec![2]),
            "Attention mechanism memory sequence lengths must have shape {1}, actural: {2}",
        ),
        (
            |s| s.memory_layer = vec![1, 5],
            "Attention memory layer weight shape error! Expected:{1,5, am_attn_size}, Got:{1,5}",
        ),
        (
            |s| s.memory_layer = vec![2, 5, 6],
            "Attention memory layer weight shape error! Expected:{1,5, am_attn_size}, Got:{2,5,6}",
        ),
        (
            |s| s.memory_layer = vec![1, 4, 6],
            "Attention memory layer weight shape error! Expected:{1,5, am_attn_size}, Got:{1,4,6}",
        ),
        (
            |s| s.query_layer = vec![1, 2],
            "Attention query layer weight shape error! Expected:{1, 2, 6}, Got: {1,2}",
        ),
        (
            |s| s.query_layer = vec![2, 2, 6],
            "Attention query layer weight shape error! Expected:{1, 2, 6}, Got: {2,2,6}",
        ),
        (
            |s| s.query_layer = vec![1, 3, 6],
            "Attention query layer weight shape error! Expected:{1, 2, 6}, Got: {1,3,6}",
        ),
        (
            |s| s.query_layer = vec![1, 2, 5],
            "Attention query layer weight shape error! Expected:{1, 2, 6}, Got: {1,2,5}",
        ),
        (|s| s.v = vec![6], "Attention v weight shape error! Expected:{1, 6}. Got: {6}"),
        (|s| s.v = vec![2, 6], "Attention v weight shape error! Expected:{1, 6}. Got: {2,6}"),
        (|s| s.v = vec![1, 5], "Attention v weight shape error! Expected:{1, 6}. Got: {1,5}"),
        (
            |s| s.attn_layer = Some(vec![1, 7]),
            "Attention layer weight shape error! Expected: {1, 7, aw_attn_size}. Got:{1,7}",
        ),
        (
            |s| s.attn_layer = Some(vec![2, 7, 3]),
            "Attention layer weight shape error! Expected: {1, 7, aw_attn_size}. Got:{2,7,3}",
        ),
    ];
    for (change, message) in cases {
        let mut s = shapes();
        change(&mut s);
        assert_eq!(refusal(&s, LENS), message);
    }
    let mut s = shapes();
    s.attn_layer = Some(vec![1, 6, 3]);
    assert_eq!(
        refusal(&s, LENS),
        "Attention layer weight shape error! Expected: {1, 7, aw_attn_size}. Got:{1,6,3}"
    );
    for len in [0, 5] {
        assert_eq!(
            refusal(&shapes(), (Some(&[2]), Some(&[len]))),
            format!(
                "Attention mechanism memory sequence lengths value must in (0, 4], while {len} found!"
            )
        );
    }
}

#[test]
fn refuses_the_lstm_shapes() {
    let w = "Input W must have shape {1,4*2,6}. Actual:";
    let r = "Input R must have shape {1,4*2,2}. Actual:";
    let b = "Input B must have shape {1,8*2}. Actual:";
    let h = "Input initial_h must have shape {1,1,2}. Actual:";
    let cases: [(fn(&mut Shapes), String); 20] = [
        (|s| s.x = vec![2, 1], "Input X must have 3 dimensions only. Actual:{2,1}".into()),
        (|s| s.w = vec![1, 8], format!("{w}{{1,8}}")),
        (|s| s.w = vec![2, 8, 6], format!("{w}{{2,8,6}}")),
        (|s| s.w = vec![1, 4, 6], format!("{w}{{1,4,6}}")),
        (|s| s.w = vec![1, 8, 3], format!("{w}{{1,8,3}}")),
        (|s| s.r = vec![1, 8], format!("{r}{{1,8}}")),
        (|s| s.r = vec![2, 8, 2], format!("{r}{{2,8,2}}")),
        (|s| s.r = vec![1, 4, 2], format!("{r}{{1,4,2}}")),
        (|s| s.r = vec![1, 8, 3], format!("{r}{{1,8,3}}")),
        (|s| s.b = Some(vec![16]), format!("{b}{{16}}")),
        (|s| s.b = Some(vec![2, 16]), format!("{b}{{2,16}}")),
        (|s| s.b = Some(vec![1, 8]), format!("{b}{{1,8}}")),
        (
            |s| s.sequence_lens = Some(vec![1, 1]),
            "Input sequence_lens must have shape {1}. Actual:{1,1}".into(),
        ),
        (
            |s| s.sequence_lens = Some(vec![2]),
            "Input sequence_lens must have shape {1}. Actual:{2}".into(),
        ),
        (|s| s.initial_h = Some(vec![1, 2]), format!("{h}{{1,2}}")),
        (|s| s.initial_h = Some(vec![2, 1, 2]), format!("{h}{{2,1,2}}")),
        (|s| s.initial_h = Some(vec![1, 2, 2]), format!("{h}{{1,2,2}}")),
        (|s| s.initial_h = Some(vec![1, 1, 3]), format!("{h}{{1,1,3}}")),
        (
            |s| s.initial_c = Some(vec![1, 1, 3]),
            "Input initial_c must have shape {1,1,2}. Actual:{1,1,3}".into(),
        ),
        (|s| s.p = Some(vec![1, 5]), "Input P must have shape {1,6}. Actual:{1,5}".into()),
    ];
    for (change, message) in cases {
        let mut s = shapes();
        change(&mut s);
        assert_eq!(refusal(&s, LENS), message);
    }
    for len in [0, 3] {
        assert_eq!(
            refusal(&shapes(), (Some(&[len]), Some(&[4]))),
            "Invalid value/s in sequence_lens. All values must be > 0 and < seq_length. seq_length=2"
        );
    }
}
