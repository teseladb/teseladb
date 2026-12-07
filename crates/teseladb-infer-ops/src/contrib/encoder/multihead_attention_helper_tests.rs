//! The input checks of MultiHeadAttention (026 T262, T374), called directly: each refusal with its exact message,
//! and the parameters of each layout of the query, key and value, of the past (shared buffer or not), the masks,
//! the attention bias and the cache indirection.

use teseladb_infer::exec::KernelError;
use teseladb_infer::tensor::{Element, JobMemory, Tensor, TensorShape};

use super::attention_base::MaskType;
use super::multihead_attention_helper::{
    MhaInputs, MhaParameters, QkvFormat, check_attention_bias, check_inputs,
};

fn tensor<T: Element + Default>(dims: &[usize]) -> Tensor<'static> {
    let n = dims.iter().product();
    let mut memory = JobMemory::new(usize::MAX);
    Tensor::from_vec(TensorShape::new(dims).unwrap(), vec![T::default(); n], &mut memory).unwrap()
}

fn f32s(dims: &[usize]) -> Tensor<'static> {
    tensor::<f32>(dims)
}

fn i32s(dims: &[usize], values: Vec<i32>) -> Tensor<'static> {
    let mut memory = JobMemory::new(usize::MAX);
    Tensor::from_vec(TensorShape::new(dims).unwrap(), values, &mut memory).unwrap()
}

/// One call's inputs, owned; by default batch 2, 3 queries over 5 keys, 2 heads of 8, values of 12 per head.
struct Case {
    query: Tensor<'static>,
    key: Option<Tensor<'static>>,
    value: Option<Tensor<'static>>,
    bias: Option<Tensor<'static>>,
    key_padding_mask: Option<Tensor<'static>>,
    attention_bias: Option<Tensor<'static>>,
    past_key: Option<Tensor<'static>>,
    past_value: Option<Tensor<'static>>,
    cache_indirection: Option<Tensor<'static>>,
    past_sequence_length: Option<Tensor<'static>>,
    share_buffer: bool,
}

impl Case {
    fn new() -> Case {
        Case {
            query: f32s(&[2, 3, 16]),
            key: Some(f32s(&[2, 5, 16])),
            value: Some(f32s(&[2, 5, 24])),
            bias: None,
            key_padding_mask: None,
            attention_bias: None,
            past_key: None,
            past_value: None,
            cache_indirection: None,
            past_sequence_length: None,
            share_buffer: false,
        }
    }

    fn with_past(mut self, dims: &[usize]) -> Case {
        self.past_key = Some(f32s(dims));
        self.past_value = Some(f32s(dims));
        self
    }

    fn run(&self) -> Result<MhaParameters, KernelError> {
        let inputs = MhaInputs {
            query: &self.query,
            key: self.key.as_ref(),
            value: self.value.as_ref(),
            bias: self.bias.as_ref(),
            key_padding_mask: self.key_padding_mask.as_ref(),
            attention_bias: self.attention_bias.as_ref(),
            past_key: self.past_key.as_ref(),
            past_value: self.past_value.as_ref(),
            cache_indirection: self.cache_indirection.as_ref(),
            past_sequence_length: self.past_sequence_length.as_ref(),
        };
        check_inputs(&inputs, 2, self.share_buffer)
    }
}

fn assert_refused(case: &Case, message: &str) {
    match case.run() {
        Err(KernelError::Invalid(m)) => assert_eq!(m, message),
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[test]
fn accepts_separate_query_key_and_value() {
    let p = Case::new().run().unwrap();
    assert_eq!(p.qkv_format, QkvFormat::QKVBsnh);
    assert_eq!(
        (p.batch_size, p.sequence_length, p.kv_sequence_length, p.total_sequence_length),
        (2, 3, 5, 5)
    );
    assert_eq!((p.hidden_size, p.v_hidden_size, p.head_size, p.v_head_size), (16, 24, 8, 12));
    assert_eq!((p.past_sequence_length, p.max_sequence_length, p.beam_width), (0, 5, 0));
    assert_eq!(p.mask_type, MaskType::None);
    assert!(
        !p.broadcast_attn_bias_dim_0
            && !p.broadcast_attn_bias_dim_1
            && !p.past_present_share_buffer
    );
}

#[test]
fn refuses_a_query_of_another_rank() {
    let mut case = Case::new();
    case.query = f32s(&[2, 3, 2, 8]);
    assert_refused(&case, "Input 'query' is expected to have 3 or 5 dimensions, got 4");
}

#[test]
fn checks_a_packed_query_key_and_value() {
    let mut case = Case::new();
    case.key = None;
    case.value = None;
    case.query = f32s(&[2, 3, 2, 3, 8]);
    let p = case.run().unwrap();
    assert_eq!(p.qkv_format, QkvFormat::QkvBsn3h);
    assert_eq!((p.hidden_size, p.kv_sequence_length), (16, 3));

    case.query = f32s(&[2, 3, 2, 2, 8]);
    assert_refused(
        &case,
        "Expect 'query' shape (batch_size, sequence_length, num_heads, 3, head_size) for packed qkv",
    );
    case.query = f32s(&[2, 3, 48]);
    assert_refused(&case, "Packed qkv of 3D BS3NH format is not support by MultiHeadAttention");

    let mut case = Case::new();
    case.key = None;
    assert_refused(&case, "Input 'value' shall absent when 'key' is absent");
}

#[test]
fn checks_a_packed_key_and_value() {
    let mut case = Case::new();
    case.value = None;
    case.key = Some(f32s(&[2, 5, 2, 2, 8]));
    let p = case.run().unwrap();
    assert_eq!(p.qkv_format, QkvFormat::QKvBsnhBsn2h);
    assert_eq!((p.kv_sequence_length, p.v_hidden_size), (5, 16));

    case.bias = Some(f32s(&[48]));
    assert_refused(&case, "Input 'bias' shall be empty when packed kv is used");
    case.bias = None;

    case.key = Some(f32s(&[2, 5, 2, 16]));
    assert_refused(&case, "Expect rank of key be 5 for packed kv");
    let wrong = "Expect 'key' shape (batch_size, kv_sequence_length, num_heads, 2, head_size) for packed kv";
    for dims in [[3, 5, 2, 2, 8], [2, 5, 3, 2, 8], [2, 5, 2, 3, 8], [2, 5, 2, 2, 4]] {
        case.key = Some(f32s(&dims));
        assert_refused(&case, wrong);
    }
    case.key = Some(f32s(&[2, 5, 2, 2, 8]));
    case.query = f32s(&[2, 3, 2, 3, 8]);
    assert_refused(&case, "Expect rank of query be 3 for packed kv");
}

#[test]
fn checks_separate_key_and_value_shapes() {
    let mut case = Case::new();
    case.query = f32s(&[2, 3, 2, 3, 8]);
    assert_refused(&case, "Expect rank of query be 3 for packed kv");

    let ranks = "Expect rank of key and value be same, and either 3 or 4";
    let refusals: [(&[usize], &[usize], &str); 7] = [
        (&[2, 5, 16], &[2, 2, 5, 8], ranks),
        (&[2, 5], &[2, 5], ranks),
        (
            &[3, 5, 16],
            &[2, 5, 24],
            "Input 'query', 'key' and 'value' shall have same dim 0 (batch_size)",
        ),
        (
            &[2, 5, 16],
            &[3, 5, 24],
            "Input 'query', 'key' and 'value' shall have same dim 0 (batch_size)",
        ),
        (&[2, 5, 8], &[2, 5, 24], "Input 'query' and 'key' shall have same dim 2 (hidden_size)"),
        (
            &[2, 5, 16],
            &[2, 4, 24],
            "Input 'key' and 'value' shall have same dim 1 (kv_sequence_length)",
        ),
        (&[2, 2, 5, 8], &[2, 2, 4, 8], ""),
    ];
    let shape = "Input 'key' and 'value' shall have same shape (batch_size, num_heads, kv_sequence_length, head_size)";
    let mut case = Case::new();
    for (key, value, message) in refusals {
        case.key = Some(f32s(key));
        case.value = Some(f32s(value));
        assert_refused(&case, if message.is_empty() { shape } else { message });
    }
    for dims in [[2, 3, 5, 8], [2, 2, 5, 4]] {
        case.key = Some(f32s(&dims));
        case.value = Some(f32s(&dims));
        assert_refused(&case, shape);
    }

    // Cross attention: key and value already split in heads.
    case.key = Some(f32s(&[2, 2, 5, 8]));
    case.value = Some(f32s(&[2, 2, 5, 8]));
    let p = case.run().unwrap();
    assert_eq!(p.qkv_format, QkvFormat::QKVBsnhBnshBnsh);
    assert_eq!((p.kv_sequence_length, p.v_hidden_size), (5, 16));
}

#[test]
fn checks_the_past_shapes() {
    let p = Case::new().with_past(&[2, 2, 4, 8]).run().unwrap();
    assert_eq!((p.past_sequence_length, p.total_sequence_length, p.max_sequence_length), (4, 9, 9));

    let mut case = Case::new().with_past(&[2, 2, 4, 8]);
    let refusals: [(&[usize], &[usize], &str); 10] = [
        (&[2, 4, 8], &[2, 2, 4, 8], "Input 'past_key' is expected to have 4 dimensions, got 3"),
        (&[2, 2, 4, 8], &[2, 4, 8], "Input 'past_value' is expected to have 4 dimensions, got 3"),
        (&[1, 2, 4, 8], &[2, 2, 4, 8], "Input 'past_key' dimension 0 should be batch_size, got 1"),
        (
            &[2, 2, 4, 8],
            &[1, 2, 4, 8],
            "Input 'past_value' dimension 0 should be batch_size, got 1",
        ),
        (
            &[2, 1, 4, 8],
            &[2, 2, 4, 8],
            "Input 'past_key' dimension 1 should be same as number of heads, got 1",
        ),
        (
            &[2, 2, 4, 8],
            &[2, 1, 4, 8],
            "Input 'past_value' dimension 1 should be same as number of heads, got 1",
        ),
        (
            &[2, 2, 4, 8],
            &[2, 2, 3, 8],
            "Input 'past_key' and 'past_value' shall have same dim 2 (past_sequence_length or max_sequence_length). \
             4 vs 3",
        ),
        (
            &[2, 2, 4, 4],
            &[2, 2, 4, 8],
            "Input 'past_key' dimension 3 should be same as head_size, got 4",
        ),
        (
            &[2, 2, 4, 8],
            &[2, 2, 4, 4],
            "Input 'past_value' dimension 3 should be same as head_size, got 4",
        ),
        (&[2, 2, 4, 8], &[2, 2, 4, 8], ""),
    ];
    for (key, value, message) in refusals {
        case.past_key = Some(f32s(key));
        case.past_value = Some(f32s(value));
        if message.is_empty() {
            case.run().unwrap();
        } else {
            assert_refused(&case, message);
        }
    }
    case.past_value = None;
    assert_refused(&case, "Input 'past_key' and 'past_value' shall be both present or both absent");
}

#[test]
fn checks_a_past_that_shares_the_present_buffer() {
    let mut case = Case::new().with_past(&[2, 2, 8, 8]);
    case.share_buffer = true;
    let one =
        "past_sequence_length tensor must be of one element when past_present_share_buffer is set";
    assert_refused(&case, one);
    case.past_sequence_length = Some(i32s(&[1, 1], vec![2]));
    assert_refused(&case, one);
    case.past_sequence_length = Some(i32s(&[2], vec![2, 2]));
    assert_refused(&case, one);
    case.past_sequence_length = Some(f32s(&[1]));
    assert!(matches!(case.run(), Err(KernelError::Tensor(_))));
    for p in [-1, 8] {
        case.past_sequence_length = Some(i32s(&[], vec![p]));
        assert_refused(
            &case,
            &format!(
                "past_sequence_length must be non-negative and less than max_sequence_length (8), got {p}"
            ),
        );
    }
    case.past_sequence_length = Some(i32s(&[1], vec![4]));
    assert_refused(
        &case,
        "past_sequence_length (4) plus kv_sequence_length (5) must not exceed max_sequence_length (8).",
    );
    case.past_sequence_length = Some(i32s(&[1], vec![3]));
    let p = case.run().unwrap();
    assert!(p.past_present_share_buffer);
    assert_eq!((p.past_sequence_length, p.total_sequence_length, p.max_sequence_length), (3, 8, 8));

    let mut case = Case::new();
    case.share_buffer = true;
    assert_refused(
        &case,
        "past_sequence_length (0) plus kv_sequence_length (5) must not exceed max_sequence_length (0).",
    );
}

#[test]
fn checks_the_bias() {
    let mut case = Case::new();
    case.bias = Some(f32s(&[56]));
    case.run().unwrap();
    case.bias = Some(f32s(&[2, 28]));
    assert_refused(&case, "Input 'bias' is expected to have 1 dimension, got 2");
    case.bias = Some(f32s(&[48]));
    assert_refused(
        &case,
        "Input 'bias' length is expected to be 2 * hidden_size + hidden_size_v, got 1",
    );
}

#[test]
fn tells_the_key_padding_mask_kinds() {
    let kinds: [(&[usize], MaskType); 4] = [
        (&[2], MaskType::KeySeqLen1d),
        (&[8], MaskType::KeySeqLenStart1d),
        (&[2, 5], MaskType::KeyPadding2d),
        (&[2, 3, 5], MaskType::Attention3d),
    ];
    let mut case = Case::new();
    for (dims, kind) in kinds {
        case.key_padding_mask = Some(i32s(dims, vec![0; dims.iter().product()]));
        assert_eq!(case.run().unwrap().mask_type, kind);
    }
    for dims in [&[3][..], &[2, 4], &[1, 5], &[2, 2, 5], &[3, 3, 5], &[2, 3, 4], &[2, 3, 5, 1]] {
        case.key_padding_mask = Some(i32s(dims, vec![0; dims.iter().product()]));
        assert_refused(&case, "Input 'key_padding_mask' shape is not expected.");
    }
}

#[test]
fn checks_the_attention_bias() {
    let mut case = Case::new();
    case.attention_bias = Some(f32s(&[1, 1, 3, 5]));
    let p = case.run().unwrap();
    assert!(p.broadcast_attn_bias_dim_0 && p.broadcast_attn_bias_dim_1);
    case.attention_bias = Some(f32s(&[2, 2, 3, 5]));
    let p = case.run().unwrap();
    assert!(!p.broadcast_attn_bias_dim_0 && !p.broadcast_attn_bias_dim_1);

    let refusals: [(&[usize], &str); 5] = [
        (&[2, 3, 5], "Input 'attention_bias' is expected to have 4 dimensions, got 3"),
        (&[3, 2, 3, 5], "Input 'attention_bias' dimension 0 should be batch_size or 1, got 3"),
        (
            &[2, 3, 3, 5],
            "Input 'attention_bias' dimension 1 should be same as number of heads or 1, got 3",
        ),
        (
            &[2, 2, 4, 5],
            "Input 'attention_bias' dimension 2 should be same as sequence_length, got 4",
        ),
        (
            &[2, 2, 3, 6],
            "Input 'attention_bias' dimension 3 should be same as total_sequence_length, got 6",
        ),
    ];
    for (dims, message) in refusals {
        case.attention_bias = Some(f32s(dims));
        assert_refused(&case, message);
        assert!(matches!(
            check_attention_bias(dims, 2, 2, 3, 5),
            Err(KernelError::Invalid(m)) if m == message
        ));
    }
}

#[test]
fn checks_the_cache_indirection() {
    let mut case = Case::new();
    case.cache_indirection = Some(i32s(&[1, 2, 7], vec![0; 14]));
    assert_eq!(case.run().unwrap().beam_width, 2);

    case.cache_indirection = Some(i32s(&[2, 7], vec![0; 14]));
    assert_refused(&case, "Input 'cache_indirection' is expected to have 3 dimensions, got 2");
    case.cache_indirection = Some(i32s(&[2, 0, 7], vec![]));
    assert_refused(&case, "Input 'cache_indirection' dimension 1 should be num_beams, got 0");
    let too_many = 1usize << 31;
    case.cache_indirection = Some(i32s(&[0, too_many, 0], vec![]));
    assert_refused(
        &case,
        &format!("Input 'cache_indirection' dimension 1 should be num_beams, got {too_many}"),
    );
    for (dims, beams) in [([1, 3, 7], 3), ([2, 2, 7], 2)] {
        case.cache_indirection = Some(i32s(&dims, vec![0; dims.iter().product()]));
        assert_refused(
            &case,
            &format!(
                "Input 'cache_indirection' dimension 0 ({}) times dimension 1 (num_beams={beams}) must equal \
                 batch_beam_size (2)",
                dims[0]
            ),
        );
    }

    // With a shared buffer the last dimension is the buffer's length.
    let mut case = Case::new().with_past(&[2, 2, 8, 8]);
    case.share_buffer = true;
    case.past_sequence_length = Some(i32s(&[1], vec![3]));
    case.cache_indirection = Some(i32s(&[1, 2, 8], vec![0; 16]));
    assert_eq!(case.run().unwrap().beam_width, 2);
    case.cache_indirection = Some(i32s(&[1, 2, 7], vec![0; 14]));
    assert_refused(
        &case,
        "Input 'cache_indirection' dimension 2 should be same as (or less than) max_sequence_length, got 7",
    );
}
