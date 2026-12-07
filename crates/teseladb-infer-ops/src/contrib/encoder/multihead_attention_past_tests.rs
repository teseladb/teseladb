//! MultiHeadAttention's past and outputs on the paths the original's tests leave out (026 T374): a past the node
//! reads only when it asks for a present, a present of the values alone, and the attention scores that keep a run off
//! the attention by blocks.

use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::tests::support::{OpTester, uniform};

const B: usize = 1;
const S: usize = 2;
const L: usize = 2;
const P: usize = 1;
const N: usize = 2;
const H: usize = 2;
const D: usize = N * H;

/// Which outputs the node asks for besides the output.
#[derive(Clone, Copy)]
struct Outputs {
    present_key: bool,
    present_value: bool,
    qk: bool,
}

/// The node, with a past of `P` positions when `past`; its outputs in order.
fn run(past: bool, outputs: Outputs) -> Vec<Vec<f32>> {
    let mut t = OpTester::with_domain("MultiHeadAttention", 1, ONNX_DOMAIN_CONTRIB);
    t.add_attribute_int("num_heads", N as i64);
    t.add_input::<f32>(&[B, S, D], &uniform(1, B * S * D, -1.0, 1.0));
    t.add_input::<f32>(&[B, L, D], &uniform(2, B * L * D, -1.0, 1.0));
    t.add_input::<f32>(&[B, L, D], &uniform(3, B * L * D, -1.0, 1.0));
    t.add_optional_input_edge::<f32>();
    t.add_optional_input_edge::<i32>();
    t.add_optional_input_edge::<f32>();
    if past {
        t.add_input::<f32>(&[B, N, P, H], &uniform(4, B * N * P * H, -1.0, 1.0));
        t.add_input::<f32>(&[B, N, P, H], &uniform(5, B * N * P * H, -1.0, 1.0));
    }
    t.add_output::<f32>(&[B, S, D], &[0.0; B * S * D]);
    let total = if past { P + L } else { L };
    for (wanted, dims) in [
        (outputs.present_key, [B, N, total, H]),
        (outputs.present_value, [B, N, total, H]),
        (outputs.qk, [B, N, S, total]),
    ] {
        if wanted {
            t.add_output::<f32>(&dims, &vec![0.0; dims.iter().product()]);
        } else {
            t.add_optional_output_edge::<f32>();
        }
    }
    let out = t.outputs().expect("MultiHeadAttention runs");
    out.iter().map(|t| t.as_slice::<f32>().expect("floats").to_vec()).collect()
}

fn assert_close(got: &[f32], want: &[f32], what: &str) {
    assert_eq!(got.len(), want.len(), "{what}");
    for (a, b) in got.iter().zip(want) {
        assert!((a - b).abs() <= 1e-5, "{what}: {got:?} against {want:?}");
    }
}

const NONE: Outputs = Outputs { present_key: false, present_value: false, qk: false };

#[test]
fn a_past_without_a_present_is_not_read() {
    let without = run(false, NONE);
    let with = run(true, NONE);
    assert_close(&with[0], &without[0], "output");
}

#[test]
fn a_present_of_the_values_alone_reads_the_past() {
    let both = run(true, Outputs { present_key: true, present_value: true, qk: false });
    let values = run(true, Outputs { present_key: false, present_value: true, qk: false });
    assert_close(&values[0], &both[0], "output");
    assert_close(&values[1], &both[2], "present value");
}

#[test]
fn the_attention_scores_give_the_output_of_the_attention_by_blocks() {
    let blocks = run(false, NONE);
    let scores = run(false, Outputs { qk: true, ..NONE });
    assert_close(&scores[0], &blocks[0], "output");
    assert_eq!(scores[1].len(), B * N * S * L);
}
