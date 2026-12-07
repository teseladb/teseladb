//! The shape and attribute checks of MRotaryEmbedding (026 T262, T374), called directly: each refusal with its
//! exact message. By default batch 1, 2 tokens, 2 heads of 8 over a cache of 4 rows of 4, sections (2, 1, 1).

use teseladb_infer::exec::KernelError;
use teseladb_infer::tensor::{JobMemory, Tensor, TensorShape};

use super::check_inputs;

fn f32s(dims: &[usize]) -> Tensor<'static> {
    let mut memory = JobMemory::new(usize::MAX);
    let n = dims.iter().product();
    Tensor::from_vec(TensorShape::new(dims).unwrap(), vec![0.0f32; n], &mut memory).unwrap()
}

struct Case {
    input: Vec<usize>,
    positions: Vec<usize>,
    cos: Vec<usize>,
    sin: Vec<usize>,
    heads: usize,
    rotary: usize,
    section: Vec<i64>,
    layout: i64,
}

fn case() -> Case {
    Case {
        input: vec![1, 2, 16],
        positions: vec![3, 1, 2],
        cos: vec![4, 4],
        sin: vec![4, 4],
        heads: 2,
        rotary: 0,
        section: vec![2, 1, 1],
        layout: 0,
    }
}

fn run(c: &Case) -> Result<(), KernelError> {
    let (x, p, cos, sin) = (f32s(&c.input), f32s(&c.positions), f32s(&c.cos), f32s(&c.sin));
    check_inputs(&x, &p, &cos, &sin, c.heads, c.rotary, &c.section, c.layout).map(|_| ())
}

#[test]
fn accepts_both_layouts_and_ranks() {
    run(&case()).unwrap();
    run(&Case { layout: 1, ..case() }).unwrap();
    run(&Case { input: vec![1, 2, 2, 8], heads: 0, ..case() }).unwrap();
    run(&Case { rotary: 4, cos: vec![4, 2], sin: vec![4, 2], section: vec![1, 1, 0], ..case() })
        .unwrap();
}

#[test]
fn refuses_bad_shapes_and_attributes() {
    let p = "MRotaryEmbedding: 'position_ids' is expected to have shape (3, batch_size, sequence_length), got";
    let cases: Vec<(Case, String)> = vec![
        (
            Case { input: vec![1, 16], ..case() },
            "MRotaryEmbedding: Input 'x' is expected to have 3 or 4 dimensions, got 2".into(),
        ),
        (Case { positions: vec![3, 2], ..case() }, format!("{p} 2 dimensions with dim[0]=3")),
        (Case { positions: vec![2, 1, 2], ..case() }, format!("{p} 3 dimensions with dim[0]=2")),
        (Case { positions: vec![], ..case() }, format!("{p} 0 dimensions")),
        (
            Case { cos: vec![4, 4, 1], ..case() },
            "MRotaryEmbedding: Input 'cos_cache' is expected to have 2 dimensions, got 3".into(),
        ),
        (
            Case { sin: vec![4, 4, 1], ..case() },
            "MRotaryEmbedding: Input 'sin_cache' is expected to have 2 dimensions, got 3".into(),
        ),
        (
            Case { sin: vec![4, 2], ..case() },
            "MRotaryEmbedding: Inputs 'cos_cache' and 'sin_cache' are expected to have the same shape".into(),
        ),
        (Case { heads: 0, ..case() }, "MRotaryEmbedding: num_heads must be greater than 0 for rank-3 input".into()),
        (
            Case { input: vec![1, 2, 15], ..case() },
            "MRotaryEmbedding: hidden_size=15 must be divisible by num_heads=2 for rank-3 input".into(),
        ),
        (
            Case { rotary: 10, ..case() },
            "MRotaryEmbedding: rotary_embedding_dim must be less than or equal to head_size".into(),
        ),
        (
            Case { rotary: 3, ..case() },
            "MRotaryEmbedding: effective rotary_embedding_dim must be positive and even for non-empty inputs, got 3"
                .into(),
        ),
        (
            Case { cos: vec![4, 3], sin: vec![4, 3], ..case() },
            "MRotaryEmbedding: Input 'cos_cache' dimension 1 should be same as head_size / 2 or rotary_embedding_dim \
             / 2, got 3"
                .into(),
        ),
        (
            Case { positions: vec![3, 2, 2], ..case() },
            "MRotaryEmbedding: Input 'position_ids' dimension 1 should be batch_size, got 2".into(),
        ),
        (
            Case { positions: vec![3, 1, 3], ..case() },
            "MRotaryEmbedding: Input 'position_ids' dimension 2 should be sequence_length, got 3".into(),
        ),
        (
            Case { section: vec![2, 2], ..case() },
            "MRotaryEmbedding: 'mrope_section' attribute must have exactly 3 elements, got 2".into(),
        ),
        (
            Case { section: vec![-1, 3, 2], ..case() },
            "MRotaryEmbedding: 'mrope_section' values must be non-negative and fit in int32".into(),
        ),
        (
            Case { section: vec![1, 1, 1], ..case() },
            "MRotaryEmbedding: sum of 'mrope_section' (3) must equal rotary_embedding_dim / 2 (4)".into(),
        ),
        (
            Case { layout: 2, ..case() },
            "MRotaryEmbedding: 'mrope_layout' must be 0 (Sectioned) or 1 (Interleaved), got 2".into(),
        ),
    ];
    for (c, message) in cases {
        match run(&c) {
            Err(KernelError::Invalid(m)) => assert_eq!(m, message),
            other => panic!("{:?}: expected a refusal, got {other:?}", c.input),
        }
    }
}
