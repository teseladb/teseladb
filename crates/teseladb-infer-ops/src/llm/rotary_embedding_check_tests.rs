//! The shape checks of RotaryEmbedding of the standard domain (026 T258, T374), called with dimensions alone: each
//! refusal with its exact message, with and without positions, for 3D and 4D inputs, and the strides of the
//! accepted layouts.

use teseladb_infer::exec::KernelError;

use super::rotary_embedding::{PositionIdsFormat, RotaryParameters, check_inputs};
use crate::tests::support::OpTester;

fn run(
    input: &[usize],
    positions: Option<&[usize]>,
    cos: &[usize],
    sin: &[usize],
    heads: usize,
    rotary: usize,
) -> Result<RotaryParameters, KernelError> {
    check_inputs(input, positions, cos, sin, heads, rotary)
}

/// A refused case with positions: cos, sin, positions, rotary dimension and the message.
type Row<'a> = (&'a [usize], &'a [usize], &'a [usize], usize, &'a str);

fn refusal(result: Result<RotaryParameters, KernelError>) -> String {
    match result {
        Err(KernelError::Invalid(m)) => m,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[test]
fn reads_3d_and_4d_layouts() {
    // 3D: batch 2, 3 tokens, 2 heads of 8; caches per token.
    let p = run(&[2, 3, 16], None, &[2, 3, 4], &[2, 3, 4], 2, 0).unwrap();
    assert_eq!(
        (p.head_size, p.num_heads, p.rotary_embedding_dim, p.max_sequence_length),
        (8, 2, 8, 3)
    );
    assert_eq!((p.head_stride, p.seq_stride, p.batch_stride), (8, 16, 48));
    assert_eq!(p.position_ids_format, PositionIdsFormat::None);
    // 4D: the heads given by the input, positions into a cache of 10 rows, half the head rotated.
    let p = run(&[2, 2, 3, 8], Some(&[2, 3]), &[10, 2], &[10, 2], 0, 4).unwrap();
    assert_eq!((p.num_heads, p.rotary_embedding_dim, p.max_sequence_length), (2, 4, 10));
    assert_eq!((p.head_stride, p.seq_stride, p.batch_stride), (24, 8, 48));
    assert_eq!(p.position_ids_format, PositionIdsFormat::PerToken);
    // 4D without heads: nothing to turn, and no head count to infer.
    let p = run(&[2, 0, 3, 8], None, &[2, 3, 4], &[2, 3, 4], 0, 0).unwrap();
    assert_eq!((p.num_heads, p.batch_stride), (0, 0));
    let p = run(&[2, 0, 3, 0], None, &[2, 3, 0], &[2, 3, 0], 0, 0).unwrap();
    assert_eq!((p.num_heads, p.head_size), (0, 0));
}

#[test]
fn a_partial_rotation_of_a_3d_input_needs_the_heads() {
    let mut t = OpTester::with_opset("RotaryEmbedding", 23);
    t.add_attribute_int("rotary_embedding_dim", 4);
    t.add_input::<f32>(&[1, 2, 8], &[0.0; 16]);
    t.add_input::<f32>(&[1, 2, 2], &[1.0; 4]);
    t.add_input::<f32>(&[1, 2, 2], &[0.0; 4]);
    t.add_output::<f32>(&[1, 2, 8], &[0.0; 16]);
    t.run_expect_failure(
        "Attribute 'num_heads' must be provided when 'rotary_embedding_dim' is specified and input is not rank-4 \
         (batch, num_heads, sequence, head).",
    );
}

#[test]
fn refuses_bad_inputs() {
    let cases: [(&[usize], usize, &str); 4] = [
        (&[2, 3], 2, "Input 'x' is expected to have 3 or 4 dimensions, got 2"),
        (&[2, 3, 16], 0, "RotaryEmbedding: num_heads must be greater than 0 for rank-3 input"),
        (
            &[2, 3, 15],
            2,
            "RotaryEmbedding: hidden_size=15 must be divisible by num_heads=2 for rank-3 input",
        ),
        (&[1 << 31, 3, 16], 2, "RotaryEmbedding: batch_size=2147483648 is out of range for int32"),
    ];
    for (input, heads, message) in cases {
        assert_eq!(refusal(run(input, None, &[2, 3, 4], &[2, 3, 4], heads, 0)), message);
    }
}

#[test]
fn refuses_bad_caches_per_token() {
    let x = [2, 3, 16];
    let cases: [(&[usize], &[usize], usize, &str); 7] = [
        (&[2, 3], &[2, 3, 4], 0, "Input 'cos_cache' is expected to have 3 dimensions, got 2"),
        (&[2, 3, 4], &[2, 3], 0, "Input 'sin_cache' is expected to have 3 dimensions, got 2"),
        (
            &[2, 3, 4],
            &[2, 3, 2],
            0,
            "Inputs 'cos_cache' and 'sin_cache' are expected to have the same shape",
        ),
        (
            &[1, 3, 4],
            &[1, 3, 4],
            0,
            "Inputs 'cos_cache' and 'sin_cache' are expected to have the same shape as input 'x', got 1 and 3",
        ),
        (
            &[2, 4, 4],
            &[2, 4, 4],
            0,
            "Inputs 'cos_cache' and 'sin_cache' are expected to have the same shape as input 'x', got 2 and 4",
        ),
        (
            &[2, 3, 4],
            &[2, 3, 4],
            10,
            "rotary_embedding_dim must be less than or equal to head_size",
        ),
        (
            &[2, 3, 2],
            &[2, 3, 2],
            0,
            "Input 'cos_cache' dimension 2 should be same as head_size / 2 or rotary_embedding_dim / 2, got 2",
        ),
    ];
    for (cos, sin, rotary, message) in cases {
        assert_eq!(refusal(run(&x, None, cos, sin, 2, rotary)), message);
    }
}

#[test]
fn refuses_bad_caches_and_positions() {
    let x = [2, 3, 16];
    let cases: [Row<'_>; 9] = [
        (
            &[10, 4, 1],
            &[10, 4],
            &[2, 3],
            0,
            "Input 'cos_cache' is expected to have 2 dimensions, got 3",
        ),
        (
            &[10, 4],
            &[10, 4, 1],
            &[2, 3],
            0,
            "Input 'sin_cache' is expected to have 2 dimensions, got 3",
        ),
        (
            &[10, 4],
            &[10, 2],
            &[2, 3],
            0,
            "Inputs 'cos_cache' and 'sin_cache' are expected to have the same shape",
        ),
        (
            &[10, 4],
            &[10, 4],
            &[6],
            0,
            "Input 'position_ids' is expected to have 2 dimensions, got 1",
        ),
        (
            &[10, 4],
            &[10, 4],
            &[2, 3],
            10,
            "rotary_embedding_dim must be less than or equal to head_size",
        ),
        (
            &[10, 4],
            &[10, 4],
            &[1, 3],
            0,
            "Input 'position_ids' dimension 0 should be of size batch_size, got 1",
        ),
        (
            &[10, 4],
            &[10, 4],
            &[2, 2],
            0,
            "Input 'position_ids' dimension 1 should be of size sequence_length, got 2",
        ),
        (
            &[10, 3],
            &[10, 3],
            &[2, 3],
            0,
            "Input 'cos_cache' dimension 1 should be same as head_size / 2 or rotary_embedding_dim / 2, got 3",
        ),
        (
            &[2, 4],
            &[2, 4],
            &[2, 3],
            0,
            "Updating cos_cache and sin_cache in RotaryEmbedding is not currently supported",
        ),
    ];
    for (cos, sin, positions, rotary, message) in cases {
        assert_eq!(refusal(run(&x, Some(positions), cos, sin, 2, rotary)), message);
    }
}
