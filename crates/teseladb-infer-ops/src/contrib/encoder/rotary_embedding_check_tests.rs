//! The shape checks of RotaryEmbedding of the original's own domain (026 T262, T374), called directly: each refusal
//! with its exact message, and the heads and head size inferred from the caches when the node gives none.

use teseladb_infer::exec::KernelError;
use teseladb_infer::tensor::{JobMemory, Tensor, TensorShape};

use super::rotary_embedding::{PositionIds, RotaryParameters, check_inputs};

fn f32s(dims: &[usize]) -> Tensor<'static> {
    let mut memory = JobMemory::new(usize::MAX);
    let n = dims.iter().product();
    Tensor::from_vec(TensorShape::new(dims).unwrap(), vec![0.0f32; n], &mut memory).unwrap()
}

fn run(
    input: &[usize],
    positions: &[usize],
    (cos, sin): (&[usize], &[usize]),
    heads: usize,
    rotary: usize,
) -> Result<RotaryParameters, KernelError> {
    check_inputs(&f32s(input), &f32s(positions), &f32s(cos), &f32s(sin), heads, rotary)
}

/// The cos and sin caches of a case.
type Caches<'a> = (&'a [usize], &'a [usize]);
/// A refused case: input, positions, caches, heads, rotary dimension and the message.
type Row<'a> = (&'a [usize], &'a [usize], Caches<'a>, usize, usize, &'a str);

fn refusal(result: Result<RotaryParameters, KernelError>) -> String {
    match result {
        Err(KernelError::Invalid(m)) => m,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[test]
fn reads_and_infers_the_heads() {
    // Given heads; an offset of positions; a cache of 4 rows of 4.
    let p = run(&[2, 3, 16], &[1], (&[4, 4], &[4, 4]), 2, 0).unwrap();
    assert_eq!((p.head_size, p.num_heads, p.position_ids_format), (8, 2, PositionIds::Offset));
    // No heads: the head size is twice the cache's width, the heads the hidden size over it.
    let p = run(&[2, 3, 16], &[2, 3], (&[4, 4], &[4, 4]), 0, 0).unwrap();
    assert_eq!((p.head_size, p.num_heads, p.position_ids_format), (8, 2, PositionIds::PerToken));
    // An empty hidden size infers no heads; a partial rotation of half the head.
    let p = run(&[2, 3, 0], &[], (&[4, 0], &[4, 0]), 0, 0).unwrap();
    assert_eq!((p.head_size, p.num_heads), (0, 0));
    let p = run(&[2, 2, 3, 8], &[], (&[4, 2], &[4, 2]), 2, 4).unwrap();
    assert_eq!((p.num_heads, p.rotary_embedding_dim, p.batch_stride), (2, 4, 48));
}

#[test]
fn refuses_bad_shapes() {
    let c = (&[4, 4][..], &[4, 4][..]);
    let cases: [Row<'_>; 16] = [
        (&[2, 16], &[1], c, 2, 0, "Input 'x' is expected to have 3 or 4 dimensions, got 2"),
        (
            &[2, 3, 16],
            &[2, 3, 1],
            c,
            2,
            0,
            "Input 'position_ids' is expected to have 0, 1, or 2 dimensions, got 3",
        ),
        (
            &[2, 3, 16],
            &[2],
            c,
            2,
            0,
            "Input 'position_ids' is expected to have 0, 1, or 2 dimensions, got 1",
        ),
        (
            &[2, 3, 16],
            &[1],
            (&[4, 4, 1], &[4, 4]),
            2,
            0,
            "Input 'cos_cache' is expected to have 2 dimensions, got 3",
        ),
        (
            &[2, 3, 16],
            &[1],
            (&[4, 4], &[4, 4, 1]),
            2,
            0,
            "Input 'sin_cache' is expected to have 2 dimensions, got 3",
        ),
        (
            &[2, 3, 16],
            &[1],
            (&[4, 4], &[4, 2]),
            2,
            0,
            "Inputs 'cos_cache' and 'sin_cache' are expected to have the same shape",
        ),
        (
            &[2, 3, 16],
            &[1],
            (&[4, 2], &[4, 2]),
            0,
            4,
            "num_heads must be provided if rotary_embedding_dim is specified",
        ),
        (
            &[2, 3, 15],
            &[1],
            c,
            2,
            0,
            "RotaryEmbedding: hidden_size=15 must be divisible by num_heads=2 for rank-3 input",
        ),
        (
            &[2, 3, 8],
            &[1],
            (&[4, 8], &[4, 8]),
            0,
            0,
            "RotaryEmbedding: cos_cache dimension (8 * 2 = 16) exceeds input hidden_size (8) when rotary_embedding_dim is 0",
        ),
        (
            &[2, 3, 16],
            &[1],
            c,
            2,
            10,
            "rotary_embedding_dim must be less than or equal to head_size",
        ),
        (
            &[2, 3, 16],
            &[3, 3],
            c,
            2,
            0,
            "Input 'position_ids' dimension 0 should be of size batch_size, got 3",
        ),
        (
            &[2, 3, 16],
            &[2, 2],
            c,
            2,
            0,
            "Input 'position_ids' dimension 1 should be of size sequence_length, got 2",
        ),
        (
            &[2, 3, 16],
            &[1],
            (&[4, 3], &[4, 3]),
            2,
            0,
            "Input 'cos_cache' dimension 1 should be same as head_size / 2 or rotary_embedding_dim / 2, got 3",
        ),
        (
            &[2, 3, 16],
            &[1],
            (&[4, 3], &[4, 3]),
            2,
            4,
            "Input 'cos_cache' dimension 1 should be same as head_size / 2 or rotary_embedding_dim / 2, got 3",
        ),
        (
            &[2, 3, 12],
            &[1],
            (&[4, 4], &[4, 4]),
            0,
            0,
            "RotaryEmbedding: hidden_size=12 must be divisible by inferred head_size=8 when inferring num_heads",
        ),
        (
            &[2, 3, 12],
            &[1],
            (&[4, 0], &[4, 0]),
            0,
            0,
            "RotaryEmbedding: head_size must be greater than 0 when inferring num_heads",
        ),
    ];
    for (input, positions, caches, heads, rotary, message) in cases {
        assert_eq!(refusal(run(input, positions, caches, heads, rotary)), message, "{input:?}");
    }
}
