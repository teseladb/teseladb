//! The input checks of Attention of the original's own domain (026 T262, T374), called directly: each refusal of
//! the input, weights, bias, `qkv_hidden_sizes`, past and mask with its exact message, and the parameters and mask
//! kinds of the accepted ones.

use teseladb_infer::exec::KernelError;
use teseladb_infer::tensor::{Element, JobMemory, Tensor, TensorShape};

use super::attention_base::{AttentionBase, MaskType, Parameters};

/// Two heads, Q, K and V of the same hidden size.
fn base() -> AttentionBase {
    AttentionBase {
        num_heads: 2,
        is_unidirectional: false,
        qkv_hidden_sizes: Vec::new(),
        require_same_hidden_size: true,
        past_present_share_buffer: false,
        do_rotary: false,
        mask_filter_value: -10000.0,
        scale: 0.0,
    }
}

fn tensor<T: Element + Default>(dims: &[usize]) -> Tensor<'static> {
    let mut memory = JobMemory::new(usize::MAX);
    let n = dims.iter().product();
    Tensor::from_vec(TensorShape::new(dims).unwrap(), vec![T::default(); n], &mut memory).unwrap()
}

fn mask(dims: &[usize], values: Vec<i32>) -> Tensor<'static> {
    let mut memory = JobMemory::new(usize::MAX);
    Tensor::from_vec(TensorShape::new(dims).unwrap(), values, &mut memory).unwrap()
}

fn shape(dims: &[usize]) -> TensorShape {
    TensorShape::new(dims).unwrap()
}

/// The shapes of one call: batch 2, 3 tokens of 8, and weights and bias of `qkv` (24 for three of 8).
struct Case {
    base: AttentionBase,
    input: TensorShape,
    weights: TensorShape,
    bias: TensorShape,
    mask: Option<Tensor<'static>>,
    past: Option<Tensor<'static>>,
    attention_bias: Option<Tensor<'static>>,
}

impl Case {
    fn new() -> Case {
        Case {
            base: base(),
            input: shape(&[2, 3, 8]),
            weights: shape(&[8, 24]),
            bias: shape(&[24]),
            mask: None,
            past: None,
            attention_bias: None,
        }
    }

    fn qkv(mut self, total: usize) -> Case {
        self.weights = shape(&[8, total]);
        self.bias = shape(&[total]);
        self
    }

    fn run(&self) -> Result<Parameters, KernelError> {
        self.base.check_inputs(
            &self.input,
            &self.weights,
            &self.bias,
            self.mask.as_ref(),
            self.past.as_ref(),
            self.attention_bias.as_ref(),
        )
    }
}

fn assert_refused(case: &Case, message: &str) {
    match case.run() {
        Err(KernelError::Invalid(m)) => assert_eq!(m, message),
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[test]
fn accepts_packed_weights_and_a_past() {
    let p = Case::new().run().unwrap();
    assert_eq!((p.batch_size, p.sequence_length, p.input_hidden_size), (2, 3, 8));
    assert_eq!((p.hidden_size, p.v_hidden_size, p.head_size, p.v_head_size), (8, 8, 4, 4));
    assert_eq!((p.past_sequence_length, p.mask_type), (0, MaskType::None));

    let mut case = Case::new();
    case.past = Some(tensor::<f32>(&[2, 2, 2, 5, 4]));
    assert_eq!(case.run().unwrap().past_sequence_length, 5);

    // Hidden sizes of their own: V twice as wide as Q and K.
    let mut case = Case::new().qkv(32);
    case.base.require_same_hidden_size = false;
    case.base.qkv_hidden_sizes = vec![8, 8, 16];
    let p = case.run().unwrap();
    assert_eq!((p.hidden_size, p.v_hidden_size, p.v_head_size), (8, 16, 8));
}

#[test]
fn refuses_bad_input_weights_and_bias() {
    let mut case = Case::new();
    case.past = Some(tensor::<f32>(&[2, 2, 2, 5, 4]));
    case.attention_bias = Some(tensor::<f32>(&[1, 1, 3, 8]));
    assert_refused(&case, "Attention cannot have both past and attention_bias");

    let mut case = Case::new();
    case.input = shape(&[2, 24]);
    assert_refused(&case, "Input 'input' is expected to have 3 dimensions, got 2");
    let mut case = Case::new();
    case.bias = shape(&[1, 24]);
    assert_refused(&case, "Input 'bias' is expected to have 1 dimension, got 2");
    let mut case = Case::new();
    case.weights = shape(&[8, 24, 1]);
    assert_refused(&case, "Input 'weights' is expected to have 2 dimensions, got 3");
    let mut case = Case::new();
    case.weights = shape(&[4, 24]);
    assert_refused(&case, "Input 1 dimension 0 should have same length as dimension 2 of input 0");
    let mut case = Case::new();
    case.bias = shape(&[12]);
    assert_refused(
        &case,
        "Input 'bias' dimension 0 should have same length as dimension 1 of input 'weights'",
    );
    assert_refused(
        &Case::new().qkv(16),
        "Input 'bias' dimension 0 (16) must be a multiple of 3 (Q, K, V are packed and have equal hidden sizes).",
    );
    let mut case = Case::new().qkv(18);
    case.base.num_heads = 4;
    assert_refused(&case, "hidden_size should be divisible by num_heads:6");
}

#[test]
fn checks_the_qkv_hidden_sizes() {
    let with = |sizes: Vec<i64>, total: usize, same: bool| {
        let mut case = Case::new().qkv(total);
        case.base.qkv_hidden_sizes = sizes;
        case.base.require_same_hidden_size = same;
        case
    };
    assert_refused(
        &with(vec![8, 8], 24, true),
        "qkv_hidden_sizes attribute should have 3 elements",
    );
    assert_refused(
        &with(vec![8, 8, 3], 24, false),
        "hidden_size should be divisible by num_heads:3",
    );
    assert_refused(
        &with(vec![8, 4, 12], 24, false),
        "qkv_hidden_sizes first element should be same as the second",
    );
    assert_refused(
        &with(vec![8, 8, 4], 21, false),
        "Input 'bias' dimension 0 should have same length as sum of Q/K/V hidden sizes: q_hidden_size=8 k_hidden_size=8 v_hidden_size=4bias_dims[0]=21",
    );
    assert_refused(&with(vec![8, 8, 4], 24, true), "Hidden size of Q, K and V shall be same");
    assert_refused(&with(vec![16, 16, -8], 24, false), "hidden size -8 is negative");
}

#[test]
fn refuses_bad_pasts() {
    let with_past = |dims: &[usize]| {
        let mut case = Case::new();
        case.past = Some(tensor::<f32>(dims));
        case
    };
    let cases: [(&[usize], &str); 5] = [
        (&[2, 2, 2, 5], "Input 'past' is expected to have 5 dimension, got 4"),
        (&[3, 2, 2, 5, 4], "Inputs 'past' dimension 0 shall have length of 2"),
        (
            &[2, 1, 2, 5, 4],
            "Inputs 'past' dimension 1 shall have same length as dimension 0 of input 0",
        ),
        (&[2, 2, 1, 5, 4], "Inputs 'past' dimension 2 shall have length of num_heads2"),
        (&[2, 2, 2, 5, 8], "Inputs 'past' dimension 4 shall have length of 4"),
    ];
    for (dims, message) in cases {
        assert_refused(&with_past(dims), message);
    }
    let mut case = with_past(&[2, 2, 2, 5, 4]);
    case.base.past_present_share_buffer = true;
    assert_refused(
        &case,
        "past_sequence_length tensor must be of one element when past_present_share_buffer is set",
    );
    let mut case = with_past(&[2, 2, 2, 5, 4]).qkv(32);
    case.base.require_same_hidden_size = false;
    case.base.qkv_hidden_sizes = vec![8, 8, 16];
    assert_refused(&case, "Input 'past' expect k_hidden_size == v_hidden_size");
}

#[test]
fn tells_the_mask_kinds() {
    // Batch 2, 3 tokens, a past of 5: 8 keys in all.
    let mut case = Case::new();
    case.past = Some(tensor::<f32>(&[2, 2, 2, 5, 4]));
    let kinds: [(&[usize], MaskType); 9] = [
        (&[2], MaskType::KeySeqLen1d),
        (&[4], MaskType::EndStart1d),
        (&[8], MaskType::KeySeqLenStart1d),
        (&[2, 8], MaskType::KeyPadding2d),
        (&[2, 1], MaskType::None),
        (&[1, 1], MaskType::None),
        (&[2, 3, 8], MaskType::Attention3d),
        (&[2, 1, 8, 8], MaskType::Megatron4d),
        (&[2, 1, 9, 9], MaskType::Megatron4d),
    ];
    for (dims, kind) in kinds {
        case.mask = Some(mask(dims, vec![1; dims.iter().product()]));
        assert_eq!(case.run().unwrap().mask_type, kind, "{dims:?}");
    }

    let one = "Inputs 'mask_index' with 1D data shall have length of batch_size or 2 * batch_size or 3 * batch_size + 2";
    let two =
        "Inputs 'mask_index' with 2D data shall have shape batch_size x total_sequence_length";
    let three = "Inputs 'mask_index' with 3D data shall have shape batch_size x sequence_length x total_sequence_length";
    let four = "Inputs 'mask_index' with 4D data shall have shape batch_size x 1 x max_sequence_length x max_sequence_length)";
    let refusals: [(&[usize], &str); 13] = [
        (&[3], one),
        (&[2, 7], two),
        (&[3, 8], two),
        (&[3, 2], two),
        (&[2, 2], two),
        (&[3, 3, 8], three),
        (&[2, 2, 8], three),
        (&[2, 3, 7], three),
        (&[3, 1, 8, 8], four),
        (&[2, 2, 8, 8], four),
        (&[2, 1, 8, 9], four),
        (&[2, 1, 7, 7], four),
        (&[2, 1, 1, 8, 8], "Input 'mask_index' is expected to have 1, 2, 3 or 4 dimensions, got 5"),
    ];
    for (dims, message) in refusals {
        case.mask = Some(mask(dims, vec![1; dims.iter().product()]));
        assert_refused(&case, message);
    }

    case.mask = Some(mask(&[2], vec![3, -1]));
    assert_refused(
        &case,
        "mask_index value -1 at index 1 is negative. mask_index end_position values must be non-negative.",
    );
    case.base.is_unidirectional = true;
    case.mask = Some(mask(&[2, 1, 8, 8], vec![1; 128]));
    assert_refused(
        &case,
        "Inputs 'mask_index' with 4D data shall have is_unidirectional set to false",
    );
}

#[test]
fn checks_the_attention_bias() {
    let mut case = Case::new();
    case.attention_bias = Some(tensor::<f32>(&[2, 2, 3, 3]));
    case.run().unwrap();
    case.attention_bias = Some(tensor::<f32>(&[2, 2, 3, 4]));
    assert_refused(
        &case,
        "Input 'attention_bias' dimension 3 should be same as total_sequence_length, got 4",
    );
}
